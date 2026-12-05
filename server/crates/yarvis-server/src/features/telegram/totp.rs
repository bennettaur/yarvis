//! RFC 6238 TOTP verification with HMAC-SHA1, the algorithm every
//! authenticator app defaults to. Pinned to the RFC's published test vectors.
//!
//! The secret is a base32 string, which is what authenticator apps expect.
//! Only decoding and verification live here; the app generates the secret at
//! enrollment. Ported from `sidecar/src/telegram/totp.ts`.

use hmac::{Hmac, Mac};
use sha1::Sha1;

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid base32 character")]
pub struct InvalidBase32;

/// Decodes an RFC 4648 base32 string. Case, trailing padding and whitespace
/// are tolerated.
pub fn base32_decode(input: &str) -> Result<Vec<u8>, InvalidBase32> {
    let upper = input.to_uppercase();
    let unpadded = upper.trim_end_matches('=');
    let mut bits = 0u32;
    let mut value = 0u32;
    let mut out = Vec::with_capacity(unpadded.len() * 5 / 8);
    for ch in unpadded.chars().filter(|c| !c.is_whitespace()) {
        let idx = BASE32_ALPHABET
            .iter()
            .position(|&a| char::from(a) == ch)
            .ok_or(InvalidBase32)?;
        value = (value << 5) | idx as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((value >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

/// The TOTP code for a base32 secret at `time_ms` (epoch millis).
pub fn generate_totp(
    secret: &str,
    time_ms: i64,
    period: i64,
    digits: u32,
) -> Result<String, InvalidBase32> {
    let key = base32_decode(secret)?;
    let counter = time_ms.div_euclid(1000).div_euclid(period);
    let mut mac = Hmac::<Sha1>::new_from_slice(&key).expect("HMAC takes a key of any length");
    mac.update(&(counter as u64).to_be_bytes());
    let hash = mac.finalize().into_bytes();
    // Dynamic truncation, RFC 4226 section 5.3.
    let offset = usize::from(hash[hash.len() - 1] & 0x0f);
    let bin = (u32::from(hash[offset] & 0x7f) << 24)
        | (u32::from(hash[offset + 1]) << 16)
        | (u32::from(hash[offset + 2]) << 8)
        | u32::from(hash[offset + 3]);
    let code = bin % 10u32.pow(digits);
    Ok(format!("{code:0width$}", width = digits as usize))
}

/// The six-digit, 30-second code every authenticator app shows.
pub fn totp_now(secret: &str, time_ms: i64) -> Result<String, InvalidBase32> {
    generate_totp(secret, time_ms, 30, 6)
}

fn same_code(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// Checks a submitted six-digit code, accepting the steps either side of now
/// to allow for clock skew between the app and the authenticator. Anything
/// that isn't six ASCII digits is refused before any crypto. A secret that
/// isn't base32 verifies nothing.
pub fn verify_totp(secret: &str, code: &str, time_ms: i64) -> bool {
    const WINDOW: i64 = 1;
    const PERIOD: i64 = 30;
    const DIGITS: u32 = 6;
    let cleaned = code.trim();
    if cleaned.len() != DIGITS as usize || !cleaned.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    (-WINDOW..=WINDOW).any(|step| {
        generate_totp(secret, time_ms + step * PERIOD * 1000, PERIOD, DIGITS)
            .is_ok_and(|expected| same_code(&expected, cleaned))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 6238 test secret: ASCII "12345678901234567890" in base32.
    const RFC_SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

    mod base32_decode {
        use super::*;

        #[test]
        fn decodes_the_rfc_test_secret_to_the_ascii_digits() {
            assert_eq!(
                base32_decode(RFC_SECRET).unwrap(),
                b"12345678901234567890".to_vec()
            );
        }

        #[test]
        fn is_tolerant_of_lowercase_spaces_and_padding() {
            assert_eq!(
                base32_decode("ge zd gn==").unwrap(),
                base32_decode("GEZDGN").unwrap()
            );
        }

        #[test]
        fn rejects_invalid_characters() {
            assert!(base32_decode("0189!").is_err());
        }
    }

    mod generate_totp {
        use super::*;

        // RFC 6238 Appendix B vectors (SHA1), truncated to 6 digits.
        #[test]
        fn matches_the_rfc_6238_vectors() {
            assert_eq!(totp_now(RFC_SECRET, 59_000).unwrap(), "287082");
            assert_eq!(totp_now(RFC_SECRET, 1_111_111_109_000).unwrap(), "081804");
            assert_eq!(totp_now(RFC_SECRET, 1_234_567_890_000).unwrap(), "005924");
        }
    }

    mod verify_totp {
        use super::*;

        const NOW: i64 = 1_111_111_109_000;

        #[test]
        fn accepts_the_current_code() {
            let code = totp_now(RFC_SECRET, NOW).unwrap();
            assert!(verify_totp(RFC_SECRET, &code, NOW));
        }

        #[test]
        fn accepts_a_code_one_step_old_clock_skew_window() {
            let prev = totp_now(RFC_SECRET, NOW - 30_000).unwrap();
            assert!(verify_totp(RFC_SECRET, &prev, NOW));
        }

        #[test]
        fn rejects_a_code_two_steps_old() {
            let old = totp_now(RFC_SECRET, NOW - 60_000).unwrap();
            assert!(!verify_totp(RFC_SECRET, &old, NOW));
        }

        #[test]
        fn rejects_wrong_and_malformed_codes_without_throwing() {
            assert!(!verify_totp(RFC_SECRET, "000000", NOW));
            assert!(!verify_totp(RFC_SECRET, "abc", NOW));
            assert!(!verify_totp(RFC_SECRET, "", NOW));
            // Unicode digits aren't ASCII digits, as JavaScript's \d didn't match them.
            assert!(!verify_totp(RFC_SECRET, "０８１８０４", NOW));
        }
    }
}
