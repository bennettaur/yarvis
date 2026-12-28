//! The vault file's format.
//!
//! One random 256-bit vault key encrypts the secrets blob with
//! XChaCha20-Poly1305. The vault key itself is never stored in the clear.
//! Each wrapper holds a copy of the vault key, encrypted under a key derived
//! from a secret the server does not keep: the vault passphrase, or a
//! recovery key the user writes down. Any one wrapper unlocks the vault.

use std::collections::BTreeMap;
use std::path::Path;

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const FORMAT_VERSION: u32 = 1;
const KEY_LEN: usize = 32;

/// Argon2id for the vault passphrase: 64 MiB and 3 passes, about half a
/// second on a laptop. Stronger than sign-in's, since a copy of `vault.json`
/// can be attacked offline with nothing else in the way, and an unlock is
/// rare. The parameters are stored in the wrapper, so they can be raised for
/// new wrappers without breaking old ones.
const PASSPHRASE_MEMORY_KIB: u32 = 64 * 1024;
const PASSPHRASE_PASSES: u32 = 3;
/// What a wrapper read from the file may ask for. Whoever can write
/// `vault.json` could otherwise make the next unlock allocate gigabytes or run
/// for hours; nothing below the current strength is accepted either.
const PASSPHRASE_MEMORY_KIB_RANGE: std::ops::RangeInclusive<u32> =
    PASSPHRASE_MEMORY_KIB..=1024 * 1024;
const PASSPHRASE_PASSES_RANGE: std::ops::RangeInclusive<u32> = PASSPHRASE_PASSES..=10;
const PASSPHRASE_WRAPPER_ID: &str = "passphrase";

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("the vault is locked")]
    Locked,
    #[error("the vault is already unlocked")]
    AlreadyUnlocked,
    #[error("there is no vault yet; run `yarvis-server vault init` on the server")]
    Uninitialized,
    /// The secret did not decrypt any matching wrapper. Deliberately carries
    /// no detail, so callers can't tell a wrong secret from a corrupt wrapper.
    #[error("wrong key or corrupt wrapper")]
    WrongKey,
    #[error("wait {0:?} before trying another passphrase")]
    TooSoon(std::time::Duration),
    #[error("the passphrase couldn't be stretched: {0}")]
    Kdf(String),
    #[error("secrets blob failed to decrypt with the vault key (file tampered or corrupt)")]
    CorruptSecrets,
    #[error("a vault already exists here")]
    AlreadyExists,
    #[error("unsupported vault format version {0}")]
    UnsupportedVersion(u32),
    #[error("bad encoding: {0}")]
    Encoding(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// The 256-bit key that encrypts the secrets. Zeroized on drop.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct VaultKey([u8; KEY_LEN]);

impl VaultKey {
    fn random() -> Self {
        let mut k = [0u8; KEY_LEN];
        rand::rng().fill_bytes(&mut k);
        Self(k)
    }
}

/// A secret that unwraps the vault key: a passphrase's derived key or a recovery key.
/// Held in a zeroizing buffer and never serialized.
pub struct UnwrapSecret(Zeroizing<Vec<u8>>);

impl UnwrapSecret {
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(Zeroizing::new(bytes))
    }
}

/// A recovery key: 32 random bytes shown to the user once, base64url encoded.
pub struct RecoveryKey(Zeroizing<String>);

impl RecoveryKey {
    pub fn generate() -> Self {
        let mut raw = Zeroizing::new([0u8; KEY_LEN]);
        rand::rng().fill_bytes(raw.as_mut());
        Self(Zeroizing::new(B64.encode(raw.as_ref())))
    }

    pub fn parse(s: &str) -> Result<Self, VaultError> {
        let raw = Zeroizing::new(
            B64.decode(s.trim())
                .map_err(|_| VaultError::Encoding("recovery key is not base64url".into()))?,
        );
        if raw.len() != KEY_LEN {
            return Err(VaultError::Encoding("recovery key must be 32 bytes".into()));
        }
        Ok(Self(Zeroizing::new(s.trim().to_owned())))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn as_unwrap_secret(&self) -> UnwrapSecret {
        let raw = B64
            .decode(self.0.as_bytes())
            .expect("validated on construction");
        UnwrapSecret::from_bytes(raw)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WrapperKind {
    /// Opened by the vault passphrase, stretched with Argon2id under
    /// `kdf_salt` with these parameters.
    Passphrase {
        kdf_salt: String,
        memory_kib: u32,
        passes: u32,
    },
    Recovery,
}

/// The vault passphrase, stretched with Argon2id into a 32-byte secret that
/// then goes through the same HKDF wrap as a recovery key. Slow on purpose:
/// run it off the async workers.
fn passphrase_secret(
    passphrase: &str,
    kdf_salt: &[u8],
    memory_kib: u32,
    passes: u32,
) -> Result<UnwrapSecret, VaultError> {
    if !PASSPHRASE_MEMORY_KIB_RANGE.contains(&memory_kib)
        || !PASSPHRASE_PASSES_RANGE.contains(&passes)
    {
        return Err(VaultError::Kdf(format!(
            "refusing Argon2 parameters of {memory_kib} KiB and {passes} passes"
        )));
    }
    let params = Params::new(memory_kib, passes, 1, Some(KEY_LEN))
        .map_err(|e| VaultError::Kdf(e.to_string()))?;
    let mut out = Zeroizing::new(vec![0u8; KEY_LEN]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), kdf_salt, &mut out)
        .map_err(|e| VaultError::Kdf(e.to_string()))?;
    Ok(UnwrapSecret(out))
}

/// A passphrase wrapper's kind and the secret it wraps with, under a new salt.
fn new_passphrase_wrapper(passphrase: &str) -> Result<(WrapperKind, UnwrapSecret), VaultError> {
    let mut salt = [0u8; 16];
    rand::rng().fill_bytes(&mut salt);
    let secret = passphrase_secret(passphrase, &salt, PASSPHRASE_MEMORY_KIB, PASSPHRASE_PASSES)?;
    Ok((
        WrapperKind::Passphrase {
            kdf_salt: B64.encode(salt),
            memory_kib: PASSPHRASE_MEMORY_KIB,
            passes: PASSPHRASE_PASSES,
        },
        secret,
    ))
}

/// The key a passphrase opens `w` with, if it does.
fn unwrap_with_passphrase(vault_id: &str, w: &Wrapper, passphrase: &str) -> Option<VaultKey> {
    let WrapperKind::Passphrase {
        kdf_salt,
        memory_kib,
        passes,
    } = &w.kind
    else {
        return None;
    };
    let salt = decode(kdf_salt).ok()?;
    let secret = passphrase_secret(passphrase, &salt, *memory_kib, *passes).ok()?;
    try_unwrap(vault_id, w, &secret)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Wrapper {
    pub id: String,
    pub label: String,
    pub kind: WrapperKind,
    hkdf_salt: String,
    nonce: String,
    wrapped_key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Sealed {
    nonce: String,
    ciphertext: String,
}

/// The on-disk vault. Everything in it is safe to store unencrypted:
/// the secrets are sealed and every wrapper is sealed.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VaultFile {
    version: u32,
    vault_id: String,
    pub wrappers: Vec<Wrapper>,
    secrets: Sealed,
}

/// Decrypted secrets, keyed by name. Values are zeroized on drop.
#[derive(Default, Serialize, Deserialize)]
pub struct Secrets(BTreeMap<String, Zeroizing<Vec<u8>>>);

impl Secrets {
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.0.get(name).map(|v| v.as_slice())
    }

    /// Returns the value it replaced, so a failed save can put it back.
    pub fn insert(&mut self, name: &str, value: Vec<u8>) -> Option<Zeroizing<Vec<u8>>> {
        self.0.insert(name.to_owned(), Zeroizing::new(value))
    }

    pub fn restore(&mut self, name: &str, previous: Option<Zeroizing<Vec<u8>>>) {
        match previous {
            Some(value) => self.0.insert(name.to_owned(), value),
            None => self.0.remove(name),
        };
    }
}

/// An unlocked vault: the file plus the vault key and decrypted secrets in memory.
pub struct Unlocked {
    pub file: VaultFile,
    key: VaultKey,
    pub secrets: Secrets,
}

fn random_b64(len: usize) -> String {
    let mut b = vec![0u8; len];
    rand::rng().fill_bytes(&mut b);
    B64.encode(b)
}

fn decode(s: &str) -> Result<Vec<u8>, VaultError> {
    B64.decode(s)
        .map_err(|e| VaultError::Encoding(e.to_string()))
}

/// Derives the key-encryption key for one wrapper. The wrapper id and vault id
/// go into `info` so a wrapper copied into another vault, or relabelled, won't open.
fn derive_kek(
    secret: &UnwrapSecret,
    hkdf_salt: &[u8],
    vault_id: &str,
    wrapper_id: &str,
) -> Zeroizing<[u8; KEY_LEN]> {
    let hk = Hkdf::<Sha256>::new(Some(hkdf_salt), &secret.0);
    let info = format!("yarvis-vault/v1/wrap/{vault_id}/{wrapper_id}");
    let mut okm = Zeroizing::new([0u8; KEY_LEN]);
    hk.expand(info.as_bytes(), okm.as_mut())
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    okm
}

fn wrapper_aad(vault_id: &str, wrapper_id: &str, kind: &WrapperKind) -> Vec<u8> {
    let kind = serde_json::to_string(kind).expect("kind serializes");
    format!("yarvis-vault/v1/wrapper/{vault_id}/{wrapper_id}/{kind}").into_bytes()
}

fn secrets_aad(vault_id: &str) -> Vec<u8> {
    format!("yarvis-vault/v1/secrets/{vault_id}").into_bytes()
}

fn seal(key: &[u8; KEY_LEN], aad: &[u8], plaintext: &[u8]) -> Sealed {
    let cipher = XChaCha20Poly1305::new(key.into());
    let mut nonce = [0u8; 24];
    rand::rng().fill_bytes(&mut nonce);
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .expect("XChaCha20-Poly1305 encryption does not fail for in-memory buffers");
    Sealed {
        nonce: B64.encode(nonce),
        ciphertext: B64.encode(ciphertext),
    }
}

fn open(key: &[u8; KEY_LEN], aad: &[u8], sealed: &Sealed) -> Option<Zeroizing<Vec<u8>>> {
    let nonce = decode(&sealed.nonce).ok()?;
    let ct = decode(&sealed.ciphertext).ok()?;
    if nonce.len() != 24 {
        return None;
    }
    let cipher = XChaCha20Poly1305::new(key.into());
    cipher
        .decrypt(XNonce::from_slice(&nonce), Payload { msg: &ct, aad })
        .ok()
        .map(Zeroizing::new)
}

fn make_wrapper(
    vault_id: &str,
    key: &VaultKey,
    id: String,
    label: String,
    kind: WrapperKind,
    secret: &UnwrapSecret,
) -> Wrapper {
    let mut hkdf_salt = [0u8; 32];
    rand::rng().fill_bytes(&mut hkdf_salt);
    let kek = derive_kek(secret, &hkdf_salt, vault_id, &id);
    let sealed = seal(&kek, &wrapper_aad(vault_id, &id, &kind), &key.0);
    Wrapper {
        id,
        label,
        kind,
        hkdf_salt: B64.encode(hkdf_salt),
        nonce: sealed.nonce,
        wrapped_key: sealed.ciphertext,
    }
}

fn try_unwrap(vault_id: &str, w: &Wrapper, secret: &UnwrapSecret) -> Option<VaultKey> {
    let salt = decode(&w.hkdf_salt).ok()?;
    let kek = derive_kek(secret, &salt, vault_id, &w.id);
    let sealed = Sealed {
        nonce: w.nonce.clone(),
        ciphertext: w.wrapped_key.clone(),
    };
    let raw = open(&kek, &wrapper_aad(vault_id, &w.id, &w.kind), &sealed)?;
    let bytes: [u8; KEY_LEN] = raw.as_slice().try_into().ok()?;
    Some(VaultKey(bytes))
}

impl VaultFile {
    /// Creates a vault with a passphrase wrapper, a recovery-key wrapper and
    /// the given secrets. Returns it already unlocked, plus the recovery key to
    /// show the user once.
    pub fn create(
        secrets: Secrets,
        passphrase: &str,
    ) -> Result<(Unlocked, RecoveryKey), VaultError> {
        let vault_id = random_b64(16);
        let key = VaultKey::random();
        let recovery = RecoveryKey::generate();
        let recovery_wrapper = make_wrapper(
            &vault_id,
            &key,
            "recovery".into(),
            "Recovery key".into(),
            WrapperKind::Recovery,
            &recovery.as_unwrap_secret(),
        );
        let (kind, secret) = new_passphrase_wrapper(passphrase)?;
        let passphrase_wrapper = make_wrapper(
            &vault_id,
            &key,
            PASSPHRASE_WRAPPER_ID.into(),
            "Vault passphrase".into(),
            kind,
            &secret,
        );
        let file = VaultFile {
            version: FORMAT_VERSION,
            vault_id,
            wrappers: vec![passphrase_wrapper, recovery_wrapper],
            secrets: Sealed {
                nonce: String::new(),
                ciphertext: String::new(),
            },
        };
        let mut unlocked = Unlocked { file, key, secrets };
        unlocked.reseal();
        Ok((unlocked, recovery))
    }

    pub fn load(path: &Path) -> Result<Self, VaultError> {
        let bytes = std::fs::read(path)?;
        let file: VaultFile =
            serde_json::from_slice(&bytes).map_err(|e| VaultError::Encoding(e.to_string()))?;
        if file.version != FORMAT_VERSION {
            return Err(VaultError::UnsupportedVersion(file.version));
        }
        Ok(file)
    }

    /// Writes atomically (temp file + rename) with 0600 permissions.
    pub fn save(&self, path: &Path) -> Result<(), VaultError> {
        let tmp = self.write_temp(path)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Writes a vault that must not replace one already at `path`: `vault
    /// init` run twice would otherwise throw away every secret. A hard link
    /// fails if `path` exists, which a check followed by a rename can't
    /// promise when two runs race.
    pub fn save_new(&self, path: &Path) -> Result<(), VaultError> {
        let tmp = self.write_temp(path)?;
        let linked = std::fs::hard_link(&tmp, path);
        std::fs::remove_file(&tmp)?;
        match linked {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(VaultError::AlreadyExists)
            }
            other => Ok(other?),
        }
    }

    /// Writes the file beside `path` and syncs it. The temp file is created
    /// fresh with 0600, so a leftover one with wider permissions is never
    /// reused.
    fn write_temp(&self, path: &Path) -> Result<std::path::PathBuf, VaultError> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = path.with_extension("json.tmp");
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let json = serde_json::to_vec_pretty(self).expect("vault serializes");
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        Ok(tmp)
    }

    /// Unlocks with the vault passphrase. Slow: the passphrase is stretched.
    pub fn unlock_with_passphrase(self, passphrase: &str) -> Result<Unlocked, VaultError> {
        let key = self
            .wrappers
            .iter()
            .find_map(|w| unwrap_with_passphrase(&self.vault_id, w, passphrase))
            .ok_or(VaultError::WrongKey)?;
        self.finish_unlock(key)
    }

    pub fn unlock_with_recovery(self, recovery: &RecoveryKey) -> Result<Unlocked, VaultError> {
        let secret = recovery.as_unwrap_secret();
        let key = self
            .wrappers
            .iter()
            .filter(|w| w.kind == WrapperKind::Recovery)
            .find_map(|w| try_unwrap(&self.vault_id, w, &secret))
            .ok_or(VaultError::WrongKey)?;
        self.finish_unlock(key)
    }

    fn finish_unlock(self, key: VaultKey) -> Result<Unlocked, VaultError> {
        let plaintext = open(&key.0, &secrets_aad(&self.vault_id), &self.secrets)
            .ok_or(VaultError::CorruptSecrets)?;
        let secrets: Secrets =
            serde_json::from_slice(&plaintext).map_err(|_| VaultError::CorruptSecrets)?;
        Ok(Unlocked {
            file: self,
            key,
            secrets,
        })
    }
}

impl Unlocked {
    /// Re-encrypts the secrets after a change. Uses a fresh nonce every time.
    pub fn reseal(&mut self) {
        let plaintext =
            Zeroizing::new(serde_json::to_vec(&self.secrets).expect("secrets serialize"));
        self.file.secrets = seal(&self.key.0, &secrets_aad(&self.file.vault_id), &plaintext);
    }

    /// Whether `passphrase` opens this vault's passphrase wrapper. Slow.
    pub fn opens_with_passphrase(&self, passphrase: &str) -> bool {
        self.file
            .wrappers
            .iter()
            .any(|w| unwrap_with_passphrase(&self.file.vault_id, w, passphrase).is_some())
    }

    pub fn opens_with_recovery(&self, recovery: &RecoveryKey) -> bool {
        let secret = recovery.as_unwrap_secret();
        self.file
            .wrappers
            .iter()
            .filter(|w| w.kind == WrapperKind::Recovery)
            .any(|w| try_unwrap(&self.file.vault_id, w, &secret).is_some())
    }

    /// Replaces the passphrase wrapper, so the old passphrase stops opening
    /// the vault once the file is written. Slow: the passphrase is stretched.
    pub fn set_passphrase(&mut self, passphrase: &str) -> Result<(), VaultError> {
        let (kind, secret) = new_passphrase_wrapper(passphrase)?;
        let wrapper = make_wrapper(
            &self.file.vault_id,
            &self.key,
            PASSPHRASE_WRAPPER_ID.into(),
            "Vault passphrase".into(),
            kind,
            &secret,
        );
        self.file
            .wrappers
            .retain(|w| !matches!(w.kind, WrapperKind::Passphrase { .. }));
        self.file.wrappers.push(wrapper);
        Ok(())
    }

    /// Replaces the recovery wrapper with a new recovery key.
    pub fn rotate_recovery_key(&mut self) -> RecoveryKey {
        let recovery = RecoveryKey::generate();
        self.file
            .wrappers
            .retain(|w| w.kind != WrapperKind::Recovery);
        let w = make_wrapper(
            &self.file.vault_id,
            &self.key,
            "recovery".into(),
            "Recovery key".into(),
            WrapperKind::Recovery,
            &recovery.as_unwrap_secret(),
        );
        self.file.wrappers.push(w);
        recovery
    }

    /// Drops the key and secrets (both zeroize on drop) and returns the locked file.
    pub fn lock(self) -> VaultFile {
        self.file.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made with argon2 0.5, hkdf 0.12, sha2 0.10 and chacha20poly1305 0.10.
    /// A dependency update that can't open it would lock existing vaults.
    #[test]
    fn a_vault_written_by_an_older_version_still_opens() {
        let stored = r#"{"version":1,"vault_id":"bmtWQk0fO_bFqe5iNgmNRA","wrappers":[{"id":"passphrase","label":"Vault passphrase","kind":{"type":"passphrase","kdf_salt":"RkkuB7mxwiYEhlgVJkPHYw","memory_kib":65536,"passes":3},"hkdf_salt":"Z2uMRgoVNZODPyAnv9uglJiF4JhMqX0XAkNLKOsYQjg","nonce":"0dr2jctisBrCleYTVxx63Jkvy6_b0wuv","wrapped_key":"3YlBpdYfiNG-P_V9aqnA9JQHuiD-ZERXhP8fIyg6yW3oQ39yyLs_1fetyNqbqCVh"},{"id":"recovery","label":"Recovery key","kind":{"type":"recovery"},"hkdf_salt":"suLtJXi5ETJp_FdaOd8r8lngne2bSUxje3S9p2Yki5U","nonce":"GsMD52j4_mRZXQR2ZY_f1nezrfbPt6Sy","wrapped_key":"EeAdjwJBfPFD3w7-mbcc0OtDXM5whi1IIZO7eSb9Q87hFlETmQ289JOsh46hIclQ"}],"secrets":{"nonce":"23ICYnz54qh8HW6HB15cwnqTUBb_auTm","ciphertext":"LJZt_s3nhJQkIGgwBecaNzJk6wTL0shdxZH_3Xpy0kfZraeDbLsVSBSdvJEQt4-2WZQraZnzwdiIsQB2r9W-BVqhXvfcEGj430xZL9dCkopEbY3Edz-BA8iKDqQsKzXzC_Q3"}}"#;
        let recovery = RecoveryKey::parse("KvID47XTl8vsVrYNoMNbG-bFN-h8x6E6wsexrtX2azY").unwrap();
        let file: VaultFile = serde_json::from_str(stored).unwrap();
        for opened in [
            file.clone().unlock_with_passphrase(PASSPHRASE),
            file.unlock_with_recovery(&recovery),
        ] {
            assert_eq!(
                opened.unwrap().secrets.get("anthropic_api_key").unwrap(),
                b"sk-test-not-real"
            );
        }
    }

    const PASSPHRASE: &str = "a vault passphrase";

    fn sample_secrets() -> Secrets {
        let mut s = Secrets::default();
        s.insert("anthropic_api_key", b"sk-test-not-real".to_vec());
        s
    }

    #[test]
    fn create_lock_and_unlock_with_recovery_key() {
        let (unlocked, recovery) = VaultFile::create(sample_secrets(), PASSPHRASE).unwrap();
        let locked = unlocked.lock();
        let reopened = locked.unlock_with_recovery(&recovery).unwrap();
        assert_eq!(
            reopened.secrets.get("anthropic_api_key").unwrap(),
            b"sk-test-not-real"
        );
    }

    #[test]
    fn wrong_recovery_key_fails_cleanly() {
        let (unlocked, _recovery) = VaultFile::create(sample_secrets(), PASSPHRASE).unwrap();
        let locked = unlocked.lock();
        let wrong = RecoveryKey::generate();
        assert!(matches!(
            locked.unlock_with_recovery(&wrong),
            Err(VaultError::WrongKey)
        ));
    }

    #[test]
    fn malformed_recovery_key_is_rejected_before_crypto() {
        assert!(RecoveryKey::parse("not base64!").is_err());
        assert!(RecoveryKey::parse("AAAA").is_err());
    }

    #[test]
    fn the_passphrase_opens_the_vault_and_a_wrong_one_does_not() {
        let (unlocked, _) = VaultFile::create(sample_secrets(), PASSPHRASE).unwrap();
        assert!(unlocked.opens_with_passphrase(PASSPHRASE));
        assert!(!unlocked.opens_with_passphrase("a vault passphrasE"));
        let locked = unlocked.lock();
        assert!(matches!(
            locked.clone().unlock_with_passphrase("not the passphrase"),
            Err(VaultError::WrongKey)
        ));
        let reopened = locked.unlock_with_passphrase(PASSPHRASE).unwrap();
        assert!(reopened.secrets.get("anthropic_api_key").is_some());
    }

    #[test]
    fn a_new_passphrase_retires_the_old_one_and_keeps_the_recovery_key() {
        let (mut unlocked, recovery) = VaultFile::create(sample_secrets(), PASSPHRASE).unwrap();
        unlocked.set_passphrase("another passphrase").unwrap();
        let passphrase_wrappers = unlocked
            .file
            .wrappers
            .iter()
            .filter(|w| matches!(w.kind, WrapperKind::Passphrase { .. }))
            .count();
        assert_eq!(passphrase_wrappers, 1);
        let locked = unlocked.lock();
        assert!(matches!(
            locked.clone().unlock_with_passphrase(PASSPHRASE),
            Err(VaultError::WrongKey)
        ));
        locked
            .clone()
            .unlock_with_passphrase("another passphrase")
            .unwrap();
        locked.unlock_with_recovery(&recovery).unwrap();
    }

    #[test]
    fn a_changed_passphrase_wrapper_does_not_open() {
        let (unlocked, _) = VaultFile::create(sample_secrets(), PASSPHRASE).unwrap();
        let locked = unlocked.lock();
        let tampered = |change: &dyn Fn(&mut Wrapper)| {
            let mut file = locked.clone();
            let w = file
                .wrappers
                .iter_mut()
                .find(|w| w.id == PASSPHRASE_WRAPPER_ID)
                .unwrap();
            change(w);
            file.unlock_with_passphrase(PASSPHRASE)
        };
        let weaker_params = |w: &mut Wrapper| {
            if let WrapperKind::Passphrase { passes, .. } = &mut w.kind {
                *passes = 1;
            }
        };
        // Refused before Argon2 runs, so this doesn't allocate 4 TiB.
        let huge_memory = |w: &mut Wrapper| {
            if let WrapperKind::Passphrase { memory_kib, .. } = &mut w.kind {
                *memory_kib = u32::MAX;
            }
        };
        let other_salt = |w: &mut Wrapper| {
            if let WrapperKind::Passphrase { kdf_salt, .. } = &mut w.kind {
                *kdf_salt = B64.encode([7u8; 16]);
            }
        };
        let flip_key = |w: &mut Wrapper| {
            let mut ct = decode(&w.wrapped_key).unwrap();
            ct[0] ^= 1;
            w.wrapped_key = B64.encode(ct);
        };
        for change in [
            &weaker_params as &dyn Fn(&mut Wrapper),
            &huge_memory,
            &other_salt,
            &flip_key,
        ] {
            assert!(matches!(tampered(change), Err(VaultError::WrongKey)));
        }
    }

    #[test]
    fn rotating_recovery_key_invalidates_the_old_one() {
        let (mut unlocked, old) = VaultFile::create(sample_secrets(), PASSPHRASE).unwrap();
        let new = unlocked.rotate_recovery_key();
        let locked = unlocked.lock();
        assert!(matches!(
            locked.clone().unlock_with_recovery(&old),
            Err(VaultError::WrongKey)
        ));
        locked.unlock_with_recovery(&new).unwrap();
    }

    #[test]
    fn tampered_secrets_fail_authentication() {
        let (unlocked, recovery) = VaultFile::create(sample_secrets(), PASSPHRASE).unwrap();
        let mut locked = unlocked.lock();
        let mut ct = decode(&locked.secrets.ciphertext).unwrap();
        ct[0] ^= 1;
        locked.secrets.ciphertext = B64.encode(ct);
        assert!(matches!(
            locked.unlock_with_recovery(&recovery),
            Err(VaultError::CorruptSecrets)
        ));
    }

    #[test]
    fn save_and_load_round_trip_with_private_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.json");
        let (mut unlocked, recovery) = VaultFile::create(sample_secrets(), PASSPHRASE).unwrap();
        unlocked.secrets.insert("another", b"value".to_vec());
        unlocked.reseal();
        unlocked.file.save(&path).unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(!on_disk.contains("sk-test-not-real"));

        let loaded = VaultFile::load(&path).unwrap();
        let reopened = loaded.unlock_with_recovery(&recovery).unwrap();
        assert_eq!(reopened.secrets.get("another").unwrap(), b"value");
    }
}
