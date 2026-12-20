//! A software stand-in for a hardware security key: its own attestation CA,
//! an attestation certificate under it, and one P-256 credential. Each field
//! that a real key sets can be changed to build what a bad key would send.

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
use yarvis_server::security_keys::webauthn::AttestationRoots;

pub const UP: u8 = 0x01;
pub const UV: u8 = 0x04;
pub const BE: u8 = 0x08;
const AT: u8 = 0x40;

pub struct FakeKey {
    ca_der: Vec<u8>,
    attestation_der: Vec<u8>,
    attestation_key: KeyPair,
    credential: SigningKey,
    pub credential_id: Vec<u8>,
    pub aaguid: [u8; 16],
    pub counter: u32,
    /// The flags the next ceremony reports.
    pub flags: u8,
    /// The attestation format registration reports.
    pub fmt: &'static str,
    /// What the browser puts in `crossOrigin`.
    pub cross_origin: bool,
}

/// What `navigator.credentials.create()` hands the page, unencoded.
pub struct Registration {
    pub client_data_json: Vec<u8>,
    pub attestation_object: Vec<u8>,
}

/// What `navigator.credentials.get()` hands the page, unencoded.
pub struct Signature {
    pub authenticator_data: Vec<u8>,
    pub client_data_json: Vec<u8>,
    pub signature: Vec<u8>,
}

impl FakeKey {
    /// `seed` picks the credential, so two keys in one test differ.
    pub fn new(seed: u8) -> Self {
        let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.distinguished_name
            .push(DnType::CommonName, "Test Key Root");
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_cert = ca.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca, ca_key);

        let attestation_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut leaf = CertificateParams::new(Vec::<String>::new()).unwrap();
        leaf.distinguished_name
            .push(DnType::OrganizationalUnitName, "Authenticator Attestation");
        leaf.distinguished_name.push(DnType::CommonName, "Test Key");
        leaf.is_ca = IsCa::ExplicitNoCa;
        let leaf_cert = leaf.signed_by(&attestation_key, &issuer).unwrap();

        Self {
            ca_der: ca_cert.der().to_vec(),
            attestation_der: leaf_cert.der().to_vec(),
            attestation_key,
            credential: SigningKey::from_bytes(&[seed.max(1); 32].into()).unwrap(),
            credential_id: vec![seed; 48],
            aaguid: [seed; 16],
            counter: 0,
            flags: UP | UV,
            fmt: "packed",
            cross_origin: false,
        }
    }

    /// Roots that trust this key's attestation, as "Test Key".
    pub fn roots(&self) -> AttestationRoots {
        AttestationRoots::from_der(&[("Test Key", self.ca_der.clone())])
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
            (Value::Integer(3.into()), Value::Integer((-7).into())),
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
        data
    }

    pub fn register(&self, rp_id: &str, origin: &str, challenge: &[u8]) -> Registration {
        let client_data_json = self.client_data("webauthn.create", origin, challenge);
        let auth_data = self.auth_data(rp_id, self.flags | AT, true);
        let mut signed = auth_data.clone();
        signed.extend_from_slice(&Sha256::digest(&client_data_json));
        let statement = match self.fmt {
            "packed" => Value::Map(vec![
                (Value::Text("alg".into()), Value::Integer((-7).into())),
                (
                    Value::Text("sig".into()),
                    Value::Bytes(self.attestation_key.sign(&signed).unwrap()),
                ),
                (
                    Value::Text("x5c".into()),
                    Value::Array(vec![Value::Bytes(self.attestation_der.clone())]),
                ),
            ]),
            _ => Value::Map(Vec::new()),
        };
        let object = Value::Map(vec![
            (Value::Text("fmt".into()), Value::Text(self.fmt.into())),
            (Value::Text("attStmt".into()), statement),
            (Value::Text("authData".into()), Value::Bytes(auth_data)),
        ]);
        let mut attestation_object = Vec::new();
        ciborium::ser::into_writer(&object, &mut attestation_object).unwrap();
        Registration {
            client_data_json,
            attestation_object,
        }
    }

    /// Signs as the key would, moving its counter on first.
    pub fn sign(&mut self, rp_id: &str, origin: &str, challenge: &[u8]) -> Signature {
        self.counter += 1;
        let client_data_json = self.client_data("webauthn.get", origin, challenge);
        let authenticator_data = self.auth_data(rp_id, self.flags, false);
        let mut signed = authenticator_data.clone();
        signed.extend_from_slice(&Sha256::digest(&client_data_json));
        let signature: DerSignature = self.credential.sign(&signed);
        Signature {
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
