//! The scoped tokens that terminals, agent sessions and the browser host
//! hold, and the key their per-session tokens are signed with.

use rand::RngCore;

const TOKEN_BYTES: usize = 32;

/// One random set per server process.
pub struct SessionTokens {
    /// `/ingest/*`, the same in every session.
    pub attention: String,
    /// The `/mcp` endpoint.
    pub mcp: String,
    /// `/browser/*`, written to the browser discovery file.
    pub browser: String,
    /// Signs `YARVIS_SESSION_TOKEN` and harness tokens. Held only by the
    /// server, never handed to a session.
    pub signing_key: String,
}

impl SessionTokens {
    pub fn new() -> Self {
        Self {
            attention: random_token(),
            mcp: random_token(),
            browser: random_token(),
            signing_key: random_token(),
        }
    }
}

impl Default for SessionTokens {
    fn default() -> Self {
        Self::new()
    }
}

/// 32 random bytes, hex-encoded.
pub fn random_token() -> String {
    let mut bytes = [0u8; TOKEN_BYTES];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
