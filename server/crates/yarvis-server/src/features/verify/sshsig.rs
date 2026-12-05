//! Ed25519 signatures in OpenSSH's SSHSIG format, the one `ssh-keygen -Y sign`
//! writes and `ssh-keygen -Y verify` checks. The merge reviewer signs with
//! this, and the verification gate in CI checks with ssh-keygen, so the bytes
//! have to match OpenSSH's PROTOCOL.sshsig exactly. The key is PKCS8, as a
//! PEM or as one line of base64 DER, the form a single-line Settings field can
//! hold; `scripts/verify/agentKey.ts` makes one.
//!
//! Ported from `sidecar/src/verify/sshsig.ts`.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ssh_key::private::Ed25519Keypair;
use ssh_key::{HashAlg, LineEnding, PrivateKey, PublicKey};
use zeroize::Zeroizing;

/// The DER of the Ed25519 algorithm identifier's OID (1.3.101.112).
const ED25519_OID: [u8; 5] = [0x06, 0x03, 0x2b, 0x65, 0x70];
/// The PKCS8 `privateKey` field for Ed25519: an OCTET STRING holding an
/// OCTET STRING of the 32-byte seed (RFC 8410).
const SEED_PREFIX: [u8; 4] = [0x04, 0x22, 0x04, 0x20];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SshSigError {
    #[error("the signing key must be an Ed25519 key")]
    NotEd25519,
    #[error("the signing key isn't a PKCS8 key")]
    Unreadable,
    #[error("could not sign: {0}")]
    Sign(String),
}

/// The key's DER bytes, from a PEM or one line of base64.
fn key_der(key: &str) -> Result<Zeroizing<Vec<u8>>, SshSigError> {
    let text = key.trim();
    let body: String = if text.starts_with("-----BEGIN") {
        text.lines()
            .filter(|line| !line.starts_with("-----"))
            .collect()
    } else {
        text.to_string()
    };
    let body: String = body.split_whitespace().collect();
    STANDARD
        .decode(body)
        .map(Zeroizing::new)
        .map_err(|_| SshSigError::Unreadable)
}

/// Reads the 32-byte seed out of a PKCS8 Ed25519 key. Both PKCS8 versions
/// put the algorithm OID before the private key field, and an Ed25519 key's
/// private key field is a fixed 34 bytes, so locating the two is enough.
fn load_keypair(key: &str) -> Result<Ed25519Keypair, SshSigError> {
    let der = key_der(key)?;
    let Some(oid_at) = der
        .windows(ED25519_OID.len())
        .position(|w| w == ED25519_OID)
    else {
        return Err(SshSigError::NotEd25519);
    };
    let after_oid = &der[oid_at + ED25519_OID.len()..];
    if !after_oid.starts_with(&SEED_PREFIX) || after_oid.len() < SEED_PREFIX.len() + 32 {
        return Err(SshSigError::Unreadable);
    }
    let mut seed = Zeroizing::new([0u8; 32]);
    seed.copy_from_slice(&after_oid[SEED_PREFIX.len()..SEED_PREFIX.len() + 32]);
    Ok(Ed25519Keypair::from_seed(&seed))
}

/// The key's `ssh-ed25519 AAAA…` line, as an allowed_signers entry names it.
pub fn ssh_public_key(private_key: &str) -> Result<String, SshSigError> {
    let keypair = load_keypair(private_key)?;
    PublicKey::from(keypair.public)
        .to_openssh()
        .map_err(|e| SshSigError::Sign(e.to_string()))
}

/// Signs `message` under `namespace` and returns the armored signature that
/// `ssh-keygen -Y sign` would write.
pub fn ssh_sign(message: &str, namespace: &str, private_key: &str) -> Result<String, SshSigError> {
    let key = PrivateKey::from(load_keypair(private_key)?);
    let signature = key
        .sign(namespace, HashAlg::Sha512, message.as_bytes())
        .and_then(|s| s.to_pem(LineEnding::LF))
        .map_err(|e| SshSigError::Sign(e.to_string()))?;
    Ok(if signature.ends_with('\n') {
        signature
    } else {
        format!("{signature}\n")
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    /// The 16 bytes before the seed in a PKCS8 v1 Ed25519 key, as Node's
    /// `export({ format: "der", type: "pkcs8" })` writes it.
    const PKCS8_V1_PREFIX: [u8; 16] = [
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ];

    /// A fresh Ed25519 key as one line of base64 PKCS8 DER.
    pub(crate) fn new_der_key() -> String {
        let mut der = PKCS8_V1_PREFIX.to_vec();
        der.extend_from_slice(&rand::random::<[u8; 32]>());
        STANDARD.encode(der)
    }

    fn pem_of(der: &str) -> String {
        format!("-----BEGIN PRIVATE KEY-----\n{der}\n-----END PRIVATE KEY-----\n")
    }

    // The real ssh-keygen checks what this writes, since matching it is the point.
    fn ssh_keygen_verifies(pem: &str, message: &str, signature: &str, namespace: &str) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let allowed = dir.path().join("allowed");
        let sig = dir.path().join("msg.sig");
        std::fs::write(
            &allowed,
            format!(
                "reviewer namespaces=\"{namespace}\" {}\n",
                ssh_public_key(pem).unwrap()
            ),
        )
        .unwrap();
        std::fs::write(&sig, signature).unwrap();
        let mut child = Command::new("ssh-keygen")
            .args(["-Y", "verify", "-f"])
            .arg(&allowed)
            .args(["-I", "reviewer", "-n", namespace, "-s"])
            .arg(&sig)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(message.as_bytes())
            .unwrap();
        child.wait().unwrap().success()
    }

    #[test]
    fn writes_a_signature_ssh_keygen_accepts() {
        let pem = pem_of(&new_der_key());
        let signature = ssh_sign("agent review data", "yarvis-agent-review", &pem).unwrap();
        assert!(ssh_keygen_verifies(
            &pem,
            "agent review data",
            &signature,
            "yarvis-agent-review"
        ));
    }

    #[test]
    fn is_refused_by_ssh_keygen_for_other_text_or_another_namespace() {
        let pem = pem_of(&new_der_key());
        let signature = ssh_sign("agent review data", "yarvis-agent-review", &pem).unwrap();
        assert!(!ssh_keygen_verifies(
            &pem,
            "changed data",
            &signature,
            "yarvis-agent-review"
        ));
        assert!(!ssh_keygen_verifies(
            &pem,
            "agent review data",
            &signature,
            "yarvis-verify"
        ));
    }

    #[test]
    fn takes_the_key_as_one_line_of_base64_der_as_a_settings_field_holds_it() {
        let der = new_der_key();
        let pem_of_same = pem_of(&der);
        assert_eq!(
            ssh_public_key(&der).unwrap(),
            ssh_public_key(&pem_of_same).unwrap()
        );
        assert!(
            ssh_sign("x", "yarvis-agent-review", &der)
                .unwrap()
                .contains("BEGIN SSH SIGNATURE")
        );
    }

    #[test]
    fn refuses_a_key_that_isnt_ed25519() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rsa");
        let status = Command::new("ssh-keygen")
            .args([
                "-q", "-t", "rsa", "-b", "2048", "-m", "PKCS8", "-N", "", "-f",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let rsa = std::fs::read_to_string(&path).unwrap();
        assert!(rsa.contains("BEGIN PRIVATE KEY"));
        let error = ssh_sign("x", "yarvis-agent-review", &rsa).unwrap_err();
        assert!(error.to_string().contains("Ed25519"));
    }
}
