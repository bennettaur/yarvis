//! Per-chat OTP unlock gate. With OTP on, a chat must submit a valid TOTP
//! code to open a time-boxed window during which its messages are handled;
//! outside the window the bot refuses to act.
//!
//! State is in memory, so a restart relocks every chat. Brute force is
//! bounded by a lockout after a handful of failures, since someone who has
//! taken over the Telegram account could spam codes.

use std::collections::HashMap;
use std::sync::Mutex;

use super::totp::verify_totp;

const DEFAULT_MAX_FAILURES: u32 = 5;
const DEFAULT_LOCKOUT_MS: i64 = 5 * 60_000;
/// Caps the doubling of successive lockouts at 32 times the base.
const MAX_LOCKOUT_SHIFT: u32 = 5;
/// How long an accepted code is remembered: past the 90 seconds or so that
/// `verify_totp` accepts it for.
const USED_CODE_MS: i64 = 2 * 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeRefusal {
    BadCode { remaining_attempts: u32 },
    LockedOut { retry_after_ms: i64 },
}

pub struct OtpGateOptions {
    pub secret: String,
    pub window_ms: i64,
    pub max_failures: Option<u32>,
    pub lockout_ms: Option<i64>,
}

#[derive(Default)]
struct ChatState {
    unlocked_until: Option<i64>,
    failures: u32,
    locked_until: Option<i64>,
    /// Lockouts since the last accepted code, so each one lasts longer.
    /// A flat lockout lets a persistent attacker grind at a constant rate.
    lockouts: u32,
}

pub struct OtpGate {
    secret: String,
    window_ms: i64,
    max_failures: u32,
    lockout_ms: i64,
    chats: Mutex<HashMap<i64, ChatState>>,
    /// Codes accepted lately and when. A code works once, so one seen in a
    /// `/tailscale` message can't then unlock the chat. Kept for the gate, not
    /// per chat, because every chat shares the secret.
    used_codes: Mutex<Vec<(String, i64)>>,
}

impl OtpGate {
    pub fn new(options: OtpGateOptions) -> Self {
        Self {
            secret: options.secret,
            window_ms: options.window_ms,
            max_failures: options.max_failures.unwrap_or(DEFAULT_MAX_FAILURES),
            lockout_ms: options.lockout_ms.unwrap_or(DEFAULT_LOCKOUT_MS),
            chats: Mutex::default(),
            used_codes: Mutex::default(),
        }
    }

    fn chats(&self) -> std::sync::MutexGuard<'_, HashMap<i64, ChatState>> {
        self.chats.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the chat has an open, unexpired window.
    pub fn is_unlocked(&self, chat_id: i64, now: i64) -> bool {
        self.unlocked_until(chat_id, now).is_some()
    }

    /// When the chat's window closes (epoch millis), or `None` when locked.
    pub fn unlocked_until(&self, chat_id: i64, now: i64) -> Option<i64> {
        self.chats()
            .get(&chat_id)
            .and_then(|c| c.unlocked_until)
            .filter(|&until| until > now)
    }

    /// Opens a window for a correct code and returns when it closes (epoch
    /// millis).
    pub fn unlock(&self, chat_id: i64, code: &str, now: i64) -> Result<i64, CodeRefusal> {
        let mut chats = self.chats();
        let chat = chats.entry(chat_id).or_default();
        self.check_code(chat, code, now)?;
        let until = now + self.window_ms;
        chat.unlocked_until = Some(until);
        Ok(until)
    }

    /// Checks a code for one action, whether or not the chat is unlocked, and
    /// leaves the window as it is.
    pub fn authorize(&self, chat_id: i64, code: &str, now: i64) -> Result<(), CodeRefusal> {
        let mut chats = self.chats();
        self.check_code(chats.entry(chat_id).or_default(), code, now)
    }

    /// A lockout answers before any crypto, so racing guesses doesn't make
    /// brute force cheaper. A correct code clears the failure count; a wrong
    /// one counts towards the lockout.
    fn check_code(&self, chat: &mut ChatState, code: &str, now: i64) -> Result<(), CodeRefusal> {
        if let Some(locked_until) = chat.locked_until.filter(|&t| t > now) {
            return Err(CodeRefusal::LockedOut {
                retry_after_ms: locked_until - now,
            });
        }

        let code = code.trim();
        let mut used_codes = self.used_codes.lock().unwrap_or_else(|e| e.into_inner());
        used_codes.retain(|(_, at)| now - at < USED_CODE_MS);
        let used = used_codes.iter().any(|(c, _)| c == code);
        if !used && verify_totp(&self.secret, code, now) {
            used_codes.push((code.to_string(), now));
            *chat = ChatState {
                unlocked_until: chat.unlocked_until,
                ..ChatState::default()
            };
            return Ok(());
        }

        let failures = chat.failures + 1;
        if failures >= self.max_failures {
            chat.failures = 0;
            let retry_after_ms = self.lockout_ms * (1i64 << chat.lockouts.min(MAX_LOCKOUT_SHIFT));
            chat.locked_until = Some(now + retry_after_ms);
            chat.lockouts += 1;
            return Err(CodeRefusal::LockedOut { retry_after_ms });
        }
        chat.failures = failures;
        Err(CodeRefusal::BadCode {
            remaining_attempts: self.max_failures - failures,
        })
    }

    /// Closes the chat's window now (`/lock`).
    pub fn lock(&self, chat_id: i64) {
        if let Some(chat) = self.chats().get_mut(&chat_id) {
            chat.unlocked_until = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::telegram::totp::totp_now;

    const SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    const WINDOW_MS: i64 = 2 * 60 * 60_000;
    const CHAT: i64 = 42;
    const NOW: i64 = 1_111_111_109_000;

    fn gate() -> OtpGate {
        OtpGate::new(OtpGateOptions {
            secret: SECRET.into(),
            window_ms: WINDOW_MS,
            max_failures: Some(3),
            lockout_ms: Some(60_000),
        })
    }

    fn code(at: i64) -> String {
        totp_now(SECRET, at).unwrap()
    }

    #[test]
    fn starts_locked() {
        assert!(!gate().is_unlocked(CHAT, 1_000));
    }

    #[test]
    fn opens_a_window_for_the_correct_code_and_reports_the_expiry() {
        let g = gate();
        let outcome = g.unlock(CHAT, &code(NOW), NOW);
        assert_eq!(outcome, Ok(NOW + WINDOW_MS));
        assert!(g.is_unlocked(CHAT, NOW));
        assert!(!g.is_unlocked(CHAT, NOW + WINDOW_MS + 1));
    }

    #[test]
    fn rejects_a_wrong_code_and_counts_down_remaining_attempts() {
        let g = gate();
        assert_eq!(
            g.unlock(CHAT, "000000", NOW),
            Err(CodeRefusal::BadCode {
                remaining_attempts: 2
            })
        );
        assert!(!g.is_unlocked(CHAT, NOW));
    }

    #[test]
    fn locks_out_after_the_failure_threshold_refusing_even_correct_codes() {
        let g = gate();
        g.unlock(CHAT, "000000", NOW).unwrap_err();
        g.unlock(CHAT, "000000", NOW).unwrap_err();
        let tripped = g.unlock(CHAT, "000000", NOW);
        assert!(matches!(tripped, Err(CodeRefusal::LockedOut { .. })));
        // A correct code during the lockout is still refused.
        assert!(matches!(
            g.unlock(CHAT, &code(NOW), NOW),
            Err(CodeRefusal::LockedOut { .. })
        ));
        // After the cooldown, the correct code works again.
        let later = NOW + 61_000;
        assert!(g.unlock(CHAT, &code(later), later).is_ok());
    }

    #[test]
    fn escalates_the_lockout_duration_on_each_successive_lockout() {
        let g = gate();
        // First lockout: 3 wrong codes, then the base lockout (60s).
        for _ in 0..3 {
            g.unlock(CHAT, "000000", NOW).unwrap_err();
        }
        assert_eq!(
            g.unlock(CHAT, "000000", NOW),
            Err(CodeRefusal::LockedOut {
                retry_after_ms: 60_000
            })
        );

        // After the cooldown, three more failures lock out for twice as long.
        let later = NOW + 60_001;
        for _ in 0..2 {
            g.unlock(CHAT, "000000", later).unwrap_err();
        }
        assert_eq!(
            g.unlock(CHAT, "000000", later),
            Err(CodeRefusal::LockedOut {
                retry_after_ms: 120_000
            })
        );
    }

    #[test]
    fn resets_the_lockout_escalation_after_a_successful_unlock() {
        let g = gate();
        for _ in 0..3 {
            g.unlock(CHAT, "000000", NOW).unwrap_err();
        }
        let after = NOW + 60_001;
        g.unlock(CHAT, &code(after), after).unwrap(); // success resets
        // A later lockout starts from the base duration again.
        let later = after + 1000;
        for _ in 0..2 {
            g.unlock(CHAT, "000000", later).unwrap_err();
        }
        assert_eq!(
            g.unlock(CHAT, "000000", later),
            Err(CodeRefusal::LockedOut {
                retry_after_ms: 60_000
            })
        );
    }

    #[test]
    fn relocks_on_lock() {
        let g = gate();
        g.unlock(CHAT, &code(NOW), NOW).unwrap();
        assert!(g.is_unlocked(CHAT, NOW));
        g.lock(CHAT);
        assert!(!g.is_unlocked(CHAT, NOW));
    }

    #[test]
    fn authorizes_one_action_without_opening_or_closing_the_window() {
        let g = gate();
        assert_eq!(g.authorize(CHAT, &code(NOW), NOW), Ok(()));
        assert!(!g.is_unlocked(CHAT, NOW));

        let later = NOW + 60_000;
        g.unlock(CHAT, &code(later), later).unwrap();
        let after = later + 60_000;
        assert_eq!(g.authorize(CHAT, &code(after), after), Ok(()));
        assert!(g.is_unlocked(CHAT, after));
    }

    #[test]
    fn accepts_a_code_only_once() {
        let g = gate();
        g.unlock(CHAT, &code(NOW), NOW).unwrap();
        assert_eq!(
            g.authorize(CHAT, &code(NOW), NOW),
            Err(CodeRefusal::BadCode {
                remaining_attempts: 2
            })
        );
        let later = NOW + 60_000;
        assert_eq!(g.authorize(CHAT, &code(later), later), Ok(()));
        assert!(g.authorize(CHAT, &code(later), later).is_err());

        // Using a newer code doesn't make the older one good again.
        let next = later + 30_000;
        assert_eq!(g.authorize(CHAT, &code(next), next), Ok(()));
        assert!(g.authorize(CHAT, &code(later), next).is_err());
        // Nor does it unlock this chat, or work in another.
        assert!(g.unlock(CHAT, &code(next), next).is_err());
        assert!(g.authorize(99, &code(next), next).is_err());
    }

    #[test]
    fn remembers_a_used_code_for_as_long_as_it_would_verify() {
        let g = gate();
        let step = NOW - NOW.rem_euclid(30_000);
        // The authenticator is a step ahead, so the code lasts longest.
        let early = code(step + 30_000);
        assert_eq!(g.authorize(CHAT, &early, step), Ok(()));
        assert!(verify_totp(SECRET, &early, step + 89_000));
        assert!(g.authorize(CHAT, &early, step + 89_000).is_err());
    }

    #[test]
    fn counts_failed_authorizations_towards_the_lockout() {
        let g = gate();
        for _ in 0..3 {
            assert!(g.authorize(CHAT, "000000", NOW).is_err());
        }
        assert!(matches!(
            g.unlock(CHAT, &code(NOW), NOW),
            Err(CodeRefusal::LockedOut { .. })
        ));
    }

    #[test]
    fn keeps_windows_independent_per_chat() {
        let g = gate();
        g.unlock(CHAT, &code(NOW), NOW).unwrap();
        assert!(g.is_unlocked(CHAT, NOW));
        assert!(!g.is_unlocked(99, NOW));
    }
}
