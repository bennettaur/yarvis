//! Checking what a hardware security key signs (WebAuthn), narrowed to what
//! Yarvis accepts:
//!
//! - ES256 (P-256) credentials only.
//! - Registration carries `packed` attestation whose certificate chains to a
//!   pinned vendor CA ([`AttestationRoots`]), so the credential's private
//!   key was made on, and can't leave, a YubiKey or a Google Titan key. A
//!   passkey synced by a password manager or a platform can't pass.
//!   The AAGUID and the certificate's FIDO extensions aren't checked: the
//!   pinned CAs issue only FIDO attestation certificates, so the chain says
//!   enough.
//! - Every ceremony needs user presence and user verification (a touch and
//!   the key's PIN), and a credential flagged backup-eligible is refused.
//! - The browser's client data must name the expected origin and challenge,
//!   and the authenticator data the expected RP ID.
//!
//! Everything here is pure: the caller supplies the challenge it issued and
//! stores what comes back.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ciborium::Value;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{DerSignature, VerifyingKey};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, TrustAnchor, UnixTime};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use webpki::{EndEntityCert, ExtendedKeyUsageValidator, KeyPurposeIdIter};

/// COSE's number for ES256: ECDSA over P-256 with SHA-256.
pub const ES256: i64 = -7;

// The authenticator data's flag bits.
/// User present: the key was touched.
const FLAG_UP: u8 = 0x01;
/// User verified: the key checked its PIN (or a fingerprint).
const FLAG_UV: u8 = 0x04;
/// Backup eligible: the credential can be synced off the device.
const FLAG_BE: u8 = 0x08;
/// Backed up: it has been.
const FLAG_BS: u8 = 0x10;
/// Attested credential data follows: set on registration.
const FLAG_AT: u8 = 0x40;
/// Extension data follows.
const FLAG_ED: u8 = 0x80;

/// The fixed start of the authenticator data: the SHA-256 of the RP ID (32
/// bytes), the flags (1) and the big-endian signature counter (4). On
/// registration the AAGUID (16), the credential id's length (2), the id and
/// its COSE public key follow.
const AUTH_DATA_HEADER: usize = 37;

/// The longest credential id WebAuthn allows.
const MAX_CREDENTIAL_ID: usize = 1023;

/// A leaf and its intermediates. Keys send two or three.
const MAX_CHAIN: usize = 4;

/// Why a registration or an assertion was refused. Shown to the user, so it
/// says what was wrong without echoing anything the key or browser sent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Refused(pub &'static str);

type Checked<T> = Result<T, Refused>;

/// What the server issued for one ceremony, to compare against what came
/// back.
#[derive(Debug, Clone, Copy)]
pub struct Expected<'a> {
    /// The host the page was served from, such as `localhost` or
    /// `mini.example.ts.net`. A credential works only for the RP ID it was
    /// made for.
    pub rp_id: &'a str,
    /// The page's origin, such as `https://mini.example.ts.net`.
    pub origin: &'a str,
    pub challenge: &'a [u8],
}

/// A credential that passed registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCredential {
    pub credential_id: Vec<u8>,
    /// The uncompressed SEC1 point (`04 || x || y`), 65 bytes.
    pub public_key: Vec<u8>,
    pub aaguid: [u8; 16],
    pub sign_count: u32,
    /// Which pinned vendor the attestation chained to, such as `YubiKey`.
    pub vendor: &'static str,
}

/// What a browser's `navigator.credentials.get()` returned.
#[derive(Debug, Clone, Copy)]
pub struct Assertion<'a> {
    pub authenticator_data: &'a [u8],
    pub client_data_json: &'a [u8],
    pub signature: &'a [u8],
}

/// The vendor CAs a registration's attestation must chain to (the trust
/// anchors), plus their published intermediates for keys that leave them out
/// of `x5c`.
///
/// An anchor must issue nothing but FIDO attestation certificates, directly
/// or through the intermediates. A CA that also serves another applet, such
/// as a YubiKey's PIV, would let that applet's key, which signs whatever it's
/// asked to, attest a credential made in software.
pub struct AttestationRoots {
    anchors: Vec<(&'static str, TrustAnchor<'static>)>,
    intermediates: Vec<CertificateDer<'static>>,
}

struct Vendor {
    name: &'static str,
    anchors: &'static str,
    intermediates: Option<&'static str>,
}

/// Fetched from developers.yubico.com/PKI and the FIDO Metadata Service
/// (Titan Security Key v2), and checked against each other where both list a
/// certificate. Each file notes every certificate's SHA-256 fingerprint, and
/// `yubico-roots.pem` why its newer anchors aren't Yubico's root.
const PINNED: &[Vendor] = &[
    Vendor {
        name: "YubiKey",
        anchors: include_str!("roots/yubico-roots.pem"),
        intermediates: None,
    },
    Vendor {
        name: "Titan Security Key",
        anchors: include_str!("roots/titan-roots.pem"),
        intermediates: Some(include_str!("roots/titan-intermediates.pem")),
    },
];

impl AttestationRoots {
    /// The YubiKey and Titan CAs built into the server.
    pub fn pinned() -> Self {
        let mut anchors = Vec::new();
        let mut intermediates = Vec::new();
        for vendor in PINNED {
            for cert in certs(vendor.anchors) {
                anchors.push((vendor.name, anchor(&cert)));
            }
            intermediates.extend(vendor.intermediates.into_iter().flat_map(certs));
        }
        Self {
            anchors,
            intermediates,
        }
    }

    /// CAs made for a test: `(vendor, DER)` anchors and DER intermediates.
    pub fn from_der(anchors: &[(&'static str, Vec<u8>)], intermediates: &[Vec<u8>]) -> Self {
        Self {
            anchors: anchors
                .iter()
                .map(|(name, der)| (*name, anchor(&CertificateDer::from(der.clone()))))
                .collect(),
            intermediates: intermediates
                .iter()
                .map(|der| CertificateDer::from(der.clone()))
                .collect(),
        }
    }
}

fn certs(pem: &'static str) -> Vec<CertificateDer<'static>> {
    CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<_, _>>()
        .expect("a pinned CA file is valid PEM")
}

fn anchor(cert: &CertificateDer<'_>) -> TrustAnchor<'static> {
    webpki::anchor_from_trusted_cert(cert)
        .expect("a pinned CA parses")
        .to_owned()
}

/// Checks a `navigator.credentials.create()` response and returns the
/// credential to store.
pub fn verify_registration(
    client_data_json: &[u8],
    attestation_object: &[u8],
    expected: Expected<'_>,
    roots: &AttestationRoots,
) -> Checked<NewCredential> {
    check_client_data(client_data_json, "webauthn.create", expected)?;
    let object = AttestationObject::parse(attestation_object)?;
    let auth = AuthData::parse(&object.auth_data)?;
    auth.check(expected.rp_id)?;
    let attested = auth.attested.ok_or(Refused("the key sent no credential"))?;

    if object.fmt != "packed" {
        return Err(Refused(
            "the key didn't attest to its make and model: allow the browser to share it, and use a YubiKey or a Titan key",
        ));
    }
    let statement = PackedStatement::parse(object.att_stmt)?;
    let leaf = EndEntityCert::try_from(&statement.x5c[0])
        .map_err(|_| Refused("the key's attestation certificate doesn't parse"))?;
    let vendor = check_chain(&leaf, &statement.x5c, roots)?;

    let mut signed = object.auth_data.clone();
    signed.extend_from_slice(&Sha256::digest(client_data_json));
    leaf.verify_signature(webpki::ring::ECDSA_P256_SHA256, &signed, &statement.sig)
        .map_err(|_| Refused("the key's attestation signature doesn't verify"))?;

    Ok(NewCredential {
        credential_id: attested.credential_id,
        public_key: attested.public_key,
        aaguid: attested.aaguid,
        sign_count: auth.sign_count,
        vendor,
    })
}

/// Checks a `navigator.credentials.get()` response against the stored
/// credential and returns the key's new signature counter.
///
/// A counter that doesn't move past `stored_count` means the credential may
/// have been cloned, so it is refused; keys that never count send 0 every
/// time.
pub fn verify_assertion(
    assertion: Assertion<'_>,
    expected: Expected<'_>,
    public_key: &[u8],
    stored_count: u32,
) -> Checked<u32> {
    check_client_data(assertion.client_data_json, "webauthn.get", expected)?;
    let auth = AuthData::parse(assertion.authenticator_data)?;
    auth.check(expected.rp_id)?;
    if auth.attested.is_some() {
        return Err(Refused("an approval can't carry a new credential"));
    }
    let key_counts = auth.sign_count != 0 || stored_count != 0;
    if key_counts && auth.sign_count <= stored_count {
        return Err(Refused(
            "the key's signature counter went backwards, so the key may have been copied",
        ));
    }

    let key = VerifyingKey::from_sec1_bytes(public_key)
        .map_err(|_| Refused("the stored public key is invalid"))?;
    let signature = DerSignature::try_from(assertion.signature)
        .map_err(|_| Refused("the signature isn't DER"))?;
    let mut signed = assertion.authenticator_data.to_vec();
    signed.extend_from_slice(&Sha256::digest(assertion.client_data_json));
    key.verify(&signed, &signature)
        .map_err(|_| Refused("the signature doesn't verify"))?;
    Ok(auth.sign_count)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    #[serde(default)]
    cross_origin: bool,
    top_origin: Option<String>,
}

fn check_client_data(json: &[u8], kind: &str, expected: Expected<'_>) -> Checked<()> {
    let data: ClientData = serde_json::from_slice(json)
        .map_err(|_| Refused("the browser's client data isn't JSON"))?;
    if data.kind != kind {
        return Err(Refused("the browser answered a different kind of request"));
    }
    let challenge = URL_SAFE_NO_PAD
        .decode(data.challenge.trim_end_matches('='))
        .map_err(|_| Refused("the browser's challenge isn't base64url"))?;
    if challenge != expected.challenge {
        return Err(Refused("the browser signed a different challenge"));
    }
    if data.origin != expected.origin {
        return Err(Refused("the browser signed for a different origin"));
    }
    // An iframe on another site could otherwise ask the key to sign for us.
    if data.cross_origin || data.top_origin.is_some() {
        return Err(Refused(
            "the request came from a page embedded in another site",
        ));
    }
    Ok(())
}

struct AuthData {
    rp_id_hash: [u8; 32],
    flags: u8,
    sign_count: u32,
    attested: Option<Attested>,
}

struct Attested {
    aaguid: [u8; 16],
    credential_id: Vec<u8>,
    public_key: Vec<u8>,
}

impl AuthData {
    fn parse(bytes: &[u8]) -> Checked<Self> {
        let short = Refused("the key's authenticator data is cut short");
        if bytes.len() < AUTH_DATA_HEADER {
            return Err(short);
        }
        let rp_id_hash = bytes[..32].try_into().expect("32 bytes");
        let flags = bytes[32];
        let sign_count = u32::from_be_bytes(bytes[33..37].try_into().expect("4 bytes"));
        let mut rest = &bytes[AUTH_DATA_HEADER..];
        // Nothing Yarvis asks for adds extensions, and allowing them would
        // mean finding where the COSE key ends some other way.
        if flags & FLAG_ED != 0 {
            return Err(Refused("the key added extensions Yarvis didn't ask for"));
        }
        let attested = if flags & FLAG_AT != 0 {
            if rest.len() < 18 {
                return Err(short);
            }
            let aaguid = rest[..16].try_into().expect("16 bytes");
            let id_len = u16::from_be_bytes([rest[16], rest[17]]) as usize;
            rest = &rest[18..];
            if id_len == 0 || id_len > MAX_CREDENTIAL_ID || rest.len() < id_len {
                return Err(Refused("the key's credential id is the wrong length"));
            }
            let credential_id = rest[..id_len].to_vec();
            rest = &rest[id_len..];
            let cose: Value = ciborium::de::from_reader(&mut rest)
                .map_err(|_| Refused("the key's public key isn't CBOR"))?;
            Some(Attested {
                aaguid,
                credential_id,
                public_key: es256_public_key(&cose)?,
            })
        } else {
            None
        };
        if !rest.is_empty() {
            return Err(Refused("the key's authenticator data has bytes left over"));
        }
        Ok(Self {
            rp_id_hash,
            flags,
            sign_count,
            attested,
        })
    }

    fn check(&self, rp_id: &str) -> Checked<()> {
        if self.rp_id_hash[..] != Sha256::digest(rp_id.as_bytes())[..] {
            return Err(Refused("the key signed for a different site"));
        }
        if self.flags & FLAG_UP == 0 {
            return Err(Refused("the key wasn't touched"));
        }
        if self.flags & FLAG_UV == 0 {
            return Err(Refused("the key didn't check its PIN: set one on the key"));
        }
        // A backup-eligible credential can be synced off the device, so a
        // signature from it no longer proves the key was in hand.
        if self.flags & (FLAG_BE | FLAG_BS) != 0 {
            return Err(Refused(
                "that credential can be synced or backed up: use a hardware security key",
            ));
        }
        Ok(())
    }
}

/// Reads a COSE EC2 key and returns its uncompressed point, refusing any
/// algorithm or curve but ES256 on P-256.
fn es256_public_key(cose: &Value) -> Checked<Vec<u8>> {
    let wrong = Refused("the key's credential isn't ES256 on P-256");
    let Value::Map(entries) = cose else {
        return Err(wrong);
    };
    let field = |label: i64| -> Option<&Value> {
        let mut found = entries
            .iter()
            .filter(|(k, _)| k.as_integer().and_then(|i| i64::try_from(i).ok()) == Some(label));
        let (_, value) = found.next()?;
        // A repeated label could mean two parsers read different keys.
        found.next().is_none().then_some(value)
    };
    let int = |label: i64| {
        field(label)
            .and_then(Value::as_integer)
            .and_then(|i| i64::try_from(i).ok())
    };
    let coordinate = |label: i64| {
        field(label)
            .and_then(Value::as_bytes)
            .filter(|b| b.len() == 32)
    };
    // Label 1 is the key type (2 is EC2), 3 the algorithm, -1 the curve (1 is
    // P-256), and -2 and -3 the point's x and y.
    if int(1) != Some(2) || int(3) != Some(ES256) || int(-1) != Some(1) {
        return Err(wrong);
    }
    let (Some(x), Some(y)) = (coordinate(-2), coordinate(-3)) else {
        return Err(wrong);
    };
    let mut point = Vec::with_capacity(65);
    point.push(0x04);
    point.extend_from_slice(x);
    point.extend_from_slice(y);
    VerifyingKey::from_sec1_bytes(&point)
        .map_err(|_| Refused("the key's public key isn't a point on P-256"))?;
    Ok(point)
}

struct AttestationObject {
    fmt: String,
    att_stmt: Value,
    auth_data: Vec<u8>,
}

impl AttestationObject {
    fn parse(mut bytes: &[u8]) -> Checked<Self> {
        let bad = || Refused("the key's attestation object isn't what WebAuthn sends");
        let value: Value = ciborium::de::from_reader(&mut bytes).map_err(|_| bad())?;
        if !bytes.is_empty() {
            return Err(bad());
        }
        let Value::Map(entries) = value else {
            return Err(bad());
        };
        let (mut fmt, mut att_stmt, mut auth_data) = (None, None, None);
        for (key, value) in entries {
            let slot = match key.as_text() {
                Some("fmt") => &mut fmt,
                Some("attStmt") => &mut att_stmt,
                Some("authData") => &mut auth_data,
                _ => return Err(bad()),
            };
            if slot.replace(value).is_some() {
                return Err(bad());
            }
        }
        Ok(Self {
            fmt: fmt.and_then(|v| v.into_text().ok()).ok_or_else(bad)?,
            att_stmt: att_stmt.ok_or_else(bad)?,
            auth_data: auth_data
                .and_then(|v| v.into_bytes().ok())
                .ok_or_else(bad)?,
        })
    }
}

struct PackedStatement {
    sig: Vec<u8>,
    x5c: Vec<CertificateDer<'static>>,
}

impl PackedStatement {
    fn parse(statement: Value) -> Checked<Self> {
        let bad =
            || Refused("the key's attestation statement isn't packed ES256 with a certificate");
        let Value::Map(entries) = statement else {
            return Err(bad());
        };
        let (mut alg, mut sig, mut x5c) = (None, None, None);
        for (key, value) in entries {
            // `ecdaaKeyId` and anything else means a form Yarvis doesn't take;
            // no `x5c` is self attestation, which proves nothing about the key.
            let slot = match key.as_text() {
                Some("alg") => &mut alg,
                Some("sig") => &mut sig,
                Some("x5c") => &mut x5c,
                _ => return Err(bad()),
            };
            if slot.replace(value).is_some() {
                return Err(bad());
            }
        }
        let alg = alg
            .and_then(|v| v.as_integer())
            .and_then(|i| i64::try_from(i).ok());
        if alg != Some(ES256) {
            return Err(bad());
        }
        let sig = sig.and_then(|v| v.into_bytes().ok()).ok_or_else(bad)?;
        let Some(Value::Array(chain)) = x5c else {
            return Err(bad());
        };
        if chain.is_empty() || chain.len() > MAX_CHAIN {
            return Err(bad());
        }
        let x5c = chain
            .into_iter()
            .map(|cert| cert.into_bytes().map(CertificateDer::from))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| bad())?;
        Ok(Self { sig, x5c })
    }
}

/// FIDO attestation certificates carry no extended key usage Yarvis could
/// require, so any (or none) is accepted; the pinned CAs are the check.
struct AnyUsage;

impl ExtendedKeyUsageValidator for AnyUsage {
    fn validate(&self, _: KeyPurposeIdIter<'_, '_>) -> Result<(), webpki::Error> {
        Ok(())
    }
}

/// Returns the vendor whose pinned CA `leaf` chains to, through `x5c`'s
/// other certificates or the pinned intermediates.
fn check_chain(
    leaf: &EndEntityCert<'_>,
    x5c: &[CertificateDer<'static>],
    roots: &AttestationRoots,
) -> Checked<&'static str> {
    let unknown = Refused("the key's attestation doesn't chain to a YubiKey or Titan CA");
    let mut intermediates = x5c[1..].to_vec();
    intermediates.extend(roots.intermediates.iter().cloned());
    let anchors: Vec<TrustAnchor<'static>> = roots.anchors.iter().map(|(_, a)| a.clone()).collect();
    // No revocation check: the vendors publish no CRLs for attestation
    // certificates.
    let path = leaf
        .verify_for_usage(
            webpki::ALL_VERIFICATION_ALGS,
            &anchors,
            &intermediates,
            UnixTime::now(),
            AnyUsage,
            None,
            None,
        )
        .map_err(|_| unknown.clone())?;
    // webpki returns the anchor it reached, not its index, so find which
    // vendor pinned it.
    let anchor = path.anchor();
    roots
        .anchors
        .iter()
        .find(|(_, a)| {
            a.subject == anchor.subject
                && a.subject_public_key_info == anchor.subject_public_key_info
        })
        .map(|(name, _)| *name)
        .ok_or(unknown)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pinned_roots_load() {
        let roots = AttestationRoots::pinned();
        let vendors: Vec<_> = roots.anchors.iter().map(|(name, _)| *name).collect();
        // Yubico's two older roots and its three FIDO Attestation CAs, then
        // Titan's root.
        assert_eq!(
            vendors,
            [
                "YubiKey",
                "YubiKey",
                "YubiKey",
                "YubiKey",
                "YubiKey",
                "Titan Security Key"
            ]
        );
        assert_eq!(roots.intermediates.len(), 1);
    }

    #[test]
    fn yubicos_shared_root_and_intermediates_are_not_trusted() {
        let roots = AttestationRoots::pinned();
        let names = |certs: Vec<&[u8]>| -> Vec<String> {
            certs
                .into_iter()
                .map(|der| String::from_utf8_lossy(der).into_owned())
                .collect()
        };
        let anchors = names(
            roots
                .anchors
                .iter()
                .map(|(_, a)| a.subject.as_ref())
                .collect(),
        );
        let pool = names(roots.intermediates.iter().map(|c| c.as_ref()).collect());
        for shared in [
            "Yubico Attestation Root 1",
            "Yubico Attestation Intermediate A 1",
            "Yubico Attestation Intermediate B 1",
        ] {
            assert!(
                !anchors.iter().chain(&pool).any(|n| n.contains(shared)),
                "{shared}"
            );
        }
        for fido in [
            "Yubico FIDO Attestation A 1",
            "Yubico FIDO Attestation B 1",
            "Yubico FIDO Attestation B2 1",
        ] {
            assert!(anchors.iter().any(|n| n.contains(fido)), "{fido}");
        }
    }
}
