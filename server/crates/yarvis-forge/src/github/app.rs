//! Acting as a GitHub App: the JWT the app signs to ask for installation
//! tokens, and the shapes of those tokens.
//!
//! The app's private key signs with `ring`, which signs RSA in constant time.
//! The `rsa` crate elsewhere in the tree has an open timing advisory
//! (RUSTSEC-2023-0071) that `server/.cargo/audit.toml` accepts only because
//! it never holds a private key, so it must not sign here.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// How far back the JWT's `iat` is set, to allow for clock drift between this
/// machine and GitHub, as GitHub's docs advise.
const JWT_BACKDATE_SECS: i64 = 60;
/// How long the JWT lasts. GitHub refuses more than ten minutes; nine leaves
/// room for drift.
const JWT_LIFETIME_SECS: i64 = 9 * 60;

/// Signs the app's JWTs. The real one holds the app's private key; tests use
/// a fake so no key is needed.
pub trait AppJwtSigner: Send + Sync {
    /// An RS256 (RSASSA-PKCS1-v1_5 with SHA-256) signature of `message`.
    fn sign_rs256(&self, message: &[u8]) -> Result<Vec<u8>, String>;
}

/// The app's RSA private key, as GitHub hands it out.
pub struct RsaPemSigner {
    key: RsaKeyPair,
}

impl std::fmt::Debug for RsaPemSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RsaPemSigner").finish_non_exhaustive()
    }
}

impl RsaPemSigner {
    /// Reads a PEM private key: PKCS#1 (`BEGIN RSA PRIVATE KEY`, what GitHub
    /// downloads) or PKCS#8 (`BEGIN PRIVATE KEY`). The error never quotes the
    /// key.
    pub fn from_pem(pem: &str) -> Result<Self, String> {
        let (label, der) = pem_body(pem)?;
        let key = match label.as_str() {
            "RSA PRIVATE KEY" => RsaKeyPair::from_der(&der),
            "PRIVATE KEY" => RsaKeyPair::from_pkcs8(&der),
            _ => {
                return Err(format!(
                    "expected an RSA private key, found a PEM \"{label}\""
                ));
            }
        }
        .map_err(|e| format!("the GitHub App private key isn't a usable RSA key: {e}"))?;
        Ok(Self { key })
    }
}

impl AppJwtSigner for RsaPemSigner {
    fn sign_rs256(&self, message: &[u8]) -> Result<Vec<u8>, String> {
        let mut signature = vec![0; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                message,
                &mut signature,
            )
            .map_err(|_| "signing the GitHub App JWT failed".to_string())?;
        Ok(signature)
    }
}

/// The label and decoded body of the first PEM block in `pem`. Text before
/// the block, such as the "Bag Attributes" lines a PKCS#12 export puts
/// there, is skipped. Line breaks
/// in the body are optional, since a key pasted into a one-line field loses
/// them.
fn pem_body(pem: &str) -> Result<(String, Vec<u8>), String> {
    let rest = pem
        .find("-----BEGIN ")
        .map(|at| &pem[at..])
        .ok_or("the GitHub App private key isn't in PEM format")?
        .strip_prefix("-----BEGIN ")
        .ok_or("the GitHub App private key isn't in PEM format")?;
    let (label, rest) = rest
        .split_once("-----")
        .ok_or("the GitHub App private key isn't in PEM format")?;
    let end = format!("-----END {label}-----");
    let (body, _) = rest
        .split_once(&end)
        .ok_or("the GitHub App private key's PEM block isn't closed")?;
    let body: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let der = STANDARD
        .decode(body)
        .map_err(|_| "the GitHub App private key's PEM body isn't base64".to_string())?;
    Ok((label.to_string(), der))
}

/// A JWT naming the app by its client ID, good for nine minutes from `now`
/// (Unix seconds), signed by `signer`.
pub fn app_jwt(client_id: &str, signer: &dyn AppJwtSigner, now: i64) -> Result<String, String> {
    let header = json!({ "alg": "RS256", "typ": "JWT" });
    let claims = json!({
        "iat": now - JWT_BACKDATE_SECS,
        "exp": now + JWT_LIFETIME_SECS,
        "iss": client_id,
    });
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header.to_string()),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let signature = signer.sign_rs256(signing_input.as_bytes())?;
    Ok(format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(signature)
    ))
}

/// What an installation token may do. Every permission not named is withheld.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallationAccess {
    /// The factory engine's own writes: pushing signed commits, opening and
    /// merging PRs. Never `workflows`, so it can't change CI.
    EngineWrite,
    /// What a builder session's `gh` reads CI with.
    ReadOnly,
}

impl InstallationAccess {
    pub fn permissions(self) -> serde_json::Value {
        match self {
            Self::EngineWrite => json!({
                "contents": "write",
                "pull_requests": "write",
                "checks": "read",
                "statuses": "read",
            }),
            Self::ReadOnly => json!({
                "contents": "read",
                "pull_requests": "read",
                "checks": "read",
                "statuses": "read",
                "actions": "read",
            }),
        }
    }
}

/// A token GitHub minted for one installation, limited to one repository.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationToken {
    pub token: String,
    /// ISO 8601, as GitHub gave it. About an hour after minting.
    pub expires_at: String,
}

impl std::fmt::Debug for InstallationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstallationToken")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FixedSigner;

    impl AppJwtSigner for FixedSigner {
        fn sign_rs256(&self, message: &[u8]) -> Result<Vec<u8>, String> {
            Ok(message.iter().rev().copied().collect())
        }
    }

    fn decode(part: &str) -> serde_json::Value {
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).unwrap()).unwrap()
    }

    #[test]
    fn the_jwt_names_the_app_and_lasts_under_ten_minutes() {
        let jwt = app_jwt("Iv1.placeholder", &FixedSigner, 1_000_000).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(decode(parts[0]), json!({ "alg": "RS256", "typ": "JWT" }));
        let claims = decode(parts[1]);
        assert_eq!(claims["iss"], "Iv1.placeholder");
        assert_eq!(claims["iat"], 1_000_000 - 60);
        assert_eq!(claims["exp"], 1_000_000 + 540);
        let signed = format!("{}.{}", parts[0], parts[1]);
        let expected: Vec<u8> = signed.bytes().rev().collect();
        assert_eq!(URL_SAFE_NO_PAD.decode(parts[2]).unwrap(), expected);
    }

    #[test]
    fn a_key_that_isnt_an_rsa_pem_is_refused_without_quoting_it() {
        for bad in [
            "",
            "not a key",
            "-----BEGIN RSA PRIVATE KEY-----\nAAAA",
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----",
            "-----BEGIN RSA PRIVATE KEY-----\n!!!!\n-----END RSA PRIVATE KEY-----",
            "-----BEGIN RSA PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----",
        ] {
            let error = RsaPemSigner::from_pem(bad).unwrap_err();
            assert!(
                !error.contains("AAAA") && !error.contains("!!!!"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_pem_pasted_onto_one_line_reads_like_the_original() {
        let lines = "-----BEGIN PRIVATE KEY-----\nAAEC\nAwQF\n-----END PRIVATE KEY-----\n";
        let one_line = "-----BEGIN PRIVATE KEY-----AAEC AwQF-----END PRIVATE KEY-----";
        let expected = ("PRIVATE KEY".to_string(), vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(pem_body(lines).unwrap(), expected);
        assert_eq!(pem_body(one_line).unwrap(), expected);
    }

    #[test]
    fn the_engine_token_never_asks_for_workflows() {
        let write = InstallationAccess::EngineWrite.permissions();
        assert!(write.get("workflows").is_none());
        let read = InstallationAccess::ReadOnly.permissions();
        assert!(read.as_object().unwrap().values().all(|v| v == "read"));
    }

    /// Test-only keys made for these tests with `ssh-keygen`. They sign
    /// nothing anywhere else.
    const PKCS1: &str = include_str!("testdata/test_app_key_pkcs1.pem");
    const PKCS8: &str = include_str!("testdata/test_app_key_pkcs8.pem");
    const EC_SEC1: &str = include_str!("testdata/test_ec_key_sec1.pem");
    const EC_PKCS8: &str = include_str!("testdata/test_ec_key_pkcs8.pem");

    /// Checks the JWT's signature with the key's public half.
    fn verifies(signer: &RsaPemSigner, jwt: &str) -> bool {
        let (signed, signature) = jwt.rsplit_once('.').unwrap();
        let public = ring::signature::UnparsedPublicKey::new(
            &ring::signature::RSA_PKCS1_2048_8192_SHA256,
            ring::signature::KeyPair::public_key(&signer.key)
                .as_ref()
                .to_vec(),
        );
        public
            .verify(
                signed.as_bytes(),
                &URL_SAFE_NO_PAD.decode(signature).unwrap(),
            )
            .is_ok()
    }

    #[test]
    fn a_real_rsa_key_signs_a_jwt_that_verifies_in_either_pem_format() {
        for pem in [PKCS1, PKCS8] {
            let signer = RsaPemSigner::from_pem(pem).unwrap();
            let jwt = app_jwt("Iv1.placeholder", &signer, 1_000_000).unwrap();
            assert!(verifies(&signer, &jwt));
            let mut tampered = jwt.clone();
            tampered.insert(5, 'x');
            assert!(!verifies(&signer, &tampered));
        }
    }

    #[test]
    fn crlf_line_ends_and_text_before_the_block_are_accepted() {
        let crlf = PKCS1.replace('\n', "\r\n");
        assert!(RsaPemSigner::from_pem(&crlf).is_ok());
        let bagged = format!(
            "Bag Attributes\n    localKeyID: 01 02 03\nKey Attributes: <No Attributes>\n{PKCS8}"
        );
        assert!(RsaPemSigner::from_pem(&bagged).is_ok());
    }

    #[test]
    fn an_ec_key_is_refused_in_either_format() {
        let error = RsaPemSigner::from_pem(EC_SEC1).unwrap_err();
        assert!(error.contains("EC PRIVATE KEY"), "{error}");
        assert!(RsaPemSigner::from_pem(EC_PKCS8).is_err());
    }
}
