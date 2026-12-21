//! A software stand-in for a hardware security key: its own attestation CA
//! (optionally with an intermediate CA under it), an attestation certificate,
//! and one P-256 credential. Each field that a real key sets can be changed
//! to build what a bad key would send.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ciborium::Value;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{DerSignature, SigningKey};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, PKCS_ECDSA_P256_SHA256,
    SigningKey as _,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use yarvis_server::security_keys::AssertionBody;
use yarvis_server::security_keys::webauthn::{Assertion, AttestationRoots, ES256};

pub const UP: u8 = 0x01;
pub const UV: u8 = 0x04;
pub const BE: u8 = 0x08;
const AT: u8 = 0x40;

pub struct FakeKey {
    root: Issuer<'static, KeyPair>,
    root_der: Vec<u8>,
    intermediate_der: Option<Vec<u8>>,
    attestation_der: Vec<u8>,
    attestation_key: KeyPair,
    credential: SigningKey,
    pub credential_id: Vec<u8>,
    pub aaguid: [u8; 16],
    counter: u32,
    /// Whether the key moves its signature counter. Some keys keep none and
    /// report 0 every time.
    pub counts: bool,
    /// The flags the next ceremony reports.
    pub flags: u8,
    /// The attestation format registration reports.
    pub fmt: &'static str,
    /// Whether `x5c` carries the intermediate CA, for a key that has one.
    pub sends_intermediate: bool,
    /// What the browser puts in `crossOrigin`.
    pub cross_origin: bool,
    /// Bytes added (and signed) after the authenticator data.
    pub auth_data_suffix: Vec<u8>,
}

/// What `navigator.credentials.create()` hands the page, unencoded.
pub struct Registration {
    pub client_data_json: Vec<u8>,
    pub attestation_object: Vec<u8>,
}

/// What `navigator.credentials.get()` hands the page, unencoded.
pub struct Signature {
    pub credential_id: Vec<u8>,
    pub authenticator_data: Vec<u8>,
    pub client_data_json: Vec<u8>,
    pub signature: Vec<u8>,
}

impl Signature {
    pub fn as_assertion(&self) -> Assertion<'_> {
        Assertion {
            authenticator_data: &self.authenticator_data,
            client_data_json: &self.client_data_json,
            signature: &self.signature,
        }
    }

    /// The body a page posts back, as `PublicKeyCredential.toJSON()` gives it.
    pub fn body(&self) -> AssertionBody {
        AssertionBody {
            credential_id: b64(&self.credential_id),
            authenticator_data: b64(&self.authenticator_data),
            client_data_json: b64(&self.client_data_json),
            signature: b64(&self.signature),
        }
    }
}

fn ca_params(name: &str) -> CertificateParams {
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.distinguished_name.push(DnType::CommonName, name);
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca
}

fn new_key() -> KeyPair {
    KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap()
}

impl FakeKey {
    /// A key whose attestation certificate the root signs directly. `seed`
    /// picks the credential, so two keys in one test differ.
    pub fn new(seed: u8) -> Self {
        Self::build(seed, false)
    }

    /// A key whose attestation certificate an intermediate CA under the root
    /// signs, as newer YubiKeys' are.
    pub fn under_intermediate(seed: u8) -> Self {
        Self::build(seed, true)
    }

    fn build(seed: u8, with_intermediate: bool) -> Self {
        let root_key = new_key();
        let root_params = ca_params("Test Key Root");
        let root_der = root_params.self_signed(&root_key).unwrap().der().to_vec();
        let root = Issuer::new(root_params, root_key);

        let (intermediate_der, intermediate) = if with_intermediate {
            let key = new_key();
            let params = ca_params("Test Key FIDO CA");
            let der = params.signed_by(&key, &root).unwrap().der().to_vec();
            (Some(der), Some(Issuer::new(params, key)))
        } else {
            (None, None)
        };

        let attestation_key = new_key();
        let mut leaf = CertificateParams::new(Vec::<String>::new()).unwrap();
        leaf.distinguished_name
            .push(DnType::OrganizationalUnitName, "Authenticator Attestation");
        leaf.distinguished_name.push(DnType::CommonName, "Test Key");
        leaf.is_ca = IsCa::ExplicitNoCa;
        let leaf_cert = leaf
            .signed_by(&attestation_key, intermediate.as_ref().unwrap_or(&root))
            .unwrap();

        Self {
            root,
            root_der,
            intermediate_der,
            attestation_der: leaf_cert.der().to_vec(),
            attestation_key,
            // A P-256 secret key can't be zero.
            credential: SigningKey::from_bytes(&[seed.max(1); 32].into()).unwrap(),
            credential_id: vec![seed; 48],
            aaguid: [seed; 16],
            counter: 0,
            counts: true,
            flags: UP | UV,
            fmt: "packed",
            sends_intermediate: true,
            cross_origin: false,
            auth_data_suffix: Vec::new(),
        }
    }

    /// Trusts this key's root, as "Test Key".
    pub fn roots(&self) -> AttestationRoots {
        AttestationRoots::from_der(&[("Test Key", self.root_der.clone())], &[])
    }

    /// The root's DER, to build a set of anchors by hand.
    pub fn root_der(&self) -> Vec<u8> {
        self.root_der.clone()
    }

    /// The intermediate CA's DER, for a key made with
    /// [`FakeKey::under_intermediate`].
    pub fn intermediate_der(&self) -> Vec<u8> {
        self.intermediate_der
            .clone()
            .expect("a key with an intermediate")
    }

    /// Another CA under this key's root, standing in for one that serves a
    /// different applet.
    pub fn sibling_ca_der(&self) -> Vec<u8> {
        ca_params("Test Key PIV CA")
            .signed_by(&new_key(), &self.root)
            .unwrap()
            .der()
            .to_vec()
    }

    pub fn public_key(&self) -> Vec<u8> {
        self.credential
            .verifying_key()
            .to_encoded_point(false)
            .as_bytes()
            .to_vec()
    }

    fn client_data(&self, kind: &str, origin: &str, challenge: &[u8]) -> Vec<u8> {
        json!({
            "type": kind,
            "challenge": URL_SAFE_NO_PAD.encode(challenge),
            "origin": origin,
            "crossOrigin": self.cross_origin,
        })
        .to_string()
        .into_bytes()
    }

    fn cose_key(&self) -> Vec<u8> {
        let point = self.credential.verifying_key().to_encoded_point(false);
        let cose = Value::Map(vec![
            (Value::Integer(1.into()), Value::Integer(2.into())),
            (Value::Integer(3.into()), Value::Integer(ES256.into())),
            (Value::Integer((-1).into()), Value::Integer(1.into())),
            (
                Value::Integer((-2).into()),
                Value::Bytes(point.x().unwrap().to_vec()),
            ),
            (
                Value::Integer((-3).into()),
                Value::Bytes(point.y().unwrap().to_vec()),
            ),
        ]);
        let mut out = Vec::new();
        ciborium::ser::into_writer(&cose, &mut out).unwrap();
        out
    }

    fn auth_data(&self, rp_id: &str, flags: u8, attested: bool) -> Vec<u8> {
        let mut data = Sha256::digest(rp_id.as_bytes()).to_vec();
        data.push(flags);
        data.extend_from_slice(&self.counter.to_be_bytes());
        if attested {
            data.extend_from_slice(&self.aaguid);
            data.extend_from_slice(&(self.credential_id.len() as u16).to_be_bytes());
            data.extend_from_slice(&self.credential_id);
            data.extend_from_slice(&self.cose_key());
        }
        data.extend_from_slice(&self.auth_data_suffix);
        data
    }

    pub fn register(&self, rp_id: &str, origin: &str, challenge: &[u8]) -> Registration {
        self.register_with(rp_id, origin, challenge, |_| {})
    }

    /// Registers, letting `edit` change the attestation object's top-level
    /// map before it is encoded.
    pub fn register_with(
        &self,
        rp_id: &str,
        origin: &str,
        challenge: &[u8],
        edit: impl FnOnce(&mut Vec<(Value, Value)>),
    ) -> Registration {
        let client_data_json = self.client_data("webauthn.create", origin, challenge);
        let auth_data = self.auth_data(rp_id, self.flags | AT, true);
        let mut signed = auth_data.clone();
        signed.extend_from_slice(&Sha256::digest(&client_data_json));
        let mut x5c = vec![Value::Bytes(self.attestation_der.clone())];
        if let (Some(intermediate), true) = (&self.intermediate_der, self.sends_intermediate) {
            x5c.push(Value::Bytes(intermediate.clone()));
        }
        let statement = match self.fmt {
            "packed" => Value::Map(vec![
                (Value::Text("alg".into()), Value::Integer(ES256.into())),
                (
                    Value::Text("sig".into()),
                    Value::Bytes(self.attestation_key.sign(&signed).unwrap()),
                ),
                (Value::Text("x5c".into()), Value::Array(x5c)),
            ]),
            _ => Value::Map(Vec::new()),
        };
        let mut object = vec![
            (Value::Text("fmt".into()), Value::Text(self.fmt.into())),
            (Value::Text("attStmt".into()), statement),
            (Value::Text("authData".into()), Value::Bytes(auth_data)),
        ];
        edit(&mut object);
        let mut attestation_object = Vec::new();
        ciborium::ser::into_writer(&Value::Map(object), &mut attestation_object).unwrap();
        Registration {
            client_data_json,
            attestation_object,
        }
    }

    /// Signs as the key would, moving its counter on first if it counts.
    pub fn sign(&mut self, rp_id: &str, origin: &str, challenge: &[u8]) -> Signature {
        if self.counts {
            self.counter += 1;
        }
        let client_data_json = self.client_data("webauthn.get", origin, challenge);
        let authenticator_data = self.auth_data(rp_id, self.flags, false);
        let mut signed = authenticator_data.clone();
        signed.extend_from_slice(&Sha256::digest(&client_data_json));
        let signature: DerSignature = self.credential.sign(&signed);
        Signature {
            credential_id: self.credential_id.clone(),
            authenticator_data,
            client_data_json,
            signature: signature.as_bytes().to_vec(),
        }
    }
}

pub fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn unb64(text: &str) -> Vec<u8> {
    URL_SAFE_NO_PAD.decode(text).unwrap()
}
