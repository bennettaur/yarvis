//! Which instance this server is, and whether it owns the background work.
//!
//! A desktop app or a second server can share one database, and only one of
//! them should run the background workers (the Telegram bot, the pollers, the
//! job scheduler, the resume sweep), which on a shared database would do the
//! same work twice.

/// Read once at startup, from the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    /// `YARVIS_INSTANCE`, or `main` for the primary instance. Sweeps that
    /// clean up after a crash key on it, so one instance never fails another's
    /// live runs.
    pub name: String,
    pub background_workers: bool,
}

/// The name of the primary instance, the one with no `YARVIS_INSTANCE`.
pub const PRIMARY: &str = "main";

impl Instance {
    pub fn from_env() -> Self {
        let name = env_value("YARVIS_INSTANCE");
        let background_workers = resolve_background_workers(
            name.is_none(),
            env_value("YARVIS_BACKGROUND_WORKERS").as_deref(),
        );
        Self {
            name: name.unwrap_or_else(|| PRIMARY.to_string()),
            background_workers,
        }
    }
}

/// The primary instance (no `YARVIS_INSTANCE`) runs the background workers
/// unless `YARVIS_BACKGROUND_WORKERS` says otherwise. Only an explicit `1`,
/// `true`, `0` or `false` overrides, so a typo leaves the default in place.
pub fn resolve_background_workers(is_primary: bool, flag: Option<&str>) -> bool {
    match flag.map(str::trim) {
        Some("1" | "true") => true,
        Some("0" | "false") => false,
        _ => is_primary,
    }
}

/// A set variable that isn't blank.
fn env_value(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_explicit_flag_overrides_the_primary_instance_default() {
        assert!(resolve_background_workers(true, None));
        assert!(!resolve_background_workers(false, None));
        assert!(resolve_background_workers(false, Some("1")));
        assert!(resolve_background_workers(false, Some(" true ")));
        assert!(!resolve_background_workers(true, Some("0")));
        assert!(resolve_background_workers(true, Some("yes")));
    }
}
