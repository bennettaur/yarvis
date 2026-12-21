//! Free space on the volumes agents fill, and the thresholds that guard them.
//!
//! Parallel agents each build in their own worktree, so a night of them can
//! fill a disk (each with its own Cargo `target` and SwiftPM `.build`). Below
//! the warning threshold the `disk-watchdog` job raises an attention item;
//! below the critical one the PTY manager refuses to start a new agent
//! session, since a full disk breaks Postgres and every session at once.
//! Neither ever deletes anything: cleaning build folders is a separate,
//! user-triggered route (`features/workspaces/disk.rs`).

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::settings::Settings;

/// Free space below which the attention bell warns, in GB (10^9 bytes).
pub const DEFAULT_WARNING_FREE_GB: u64 = 100;
/// Free space below which no new agent session starts, in GB.
pub const DEFAULT_CRITICAL_FREE_GB: u64 = 25;
/// The highest threshold a save accepts. Far above any disk, so it only
/// catches a typo of extra zeros.
pub const MAX_THRESHOLD_GB: u64 = 100_000;

const BYTES_PER_GB: u64 = 1_000_000_000;

/// The thresholds in force, in bytes. Zero turns that check off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Thresholds {
    pub warning_bytes: u64,
    pub critical_bytes: u64,
}

impl Thresholds {
    pub fn from_settings(settings: &Settings) -> Self {
        Self::from_gb(
            settings
                .disk_warning_free_gb
                .unwrap_or(DEFAULT_WARNING_FREE_GB),
            settings
                .disk_critical_free_gb
                .unwrap_or(DEFAULT_CRITICAL_FREE_GB),
        )
    }

    fn from_gb(warning: u64, critical: u64) -> Self {
        Self {
            warning_bytes: warning.saturating_mul(BYTES_PER_GB),
            critical_bytes: critical.saturating_mul(BYTES_PER_GB),
        }
    }

    pub fn level(&self, available_bytes: u64) -> Level {
        if available_bytes < self.critical_bytes {
            Level::Critical
        } else if available_bytes < self.warning_bytes {
            Level::Warning
        } else {
            Level::Ok
        }
    }
}

/// Checks a save of the two thresholds, as the user typed them (`None` is
/// the default). Critical above warning would block sessions before ever
/// warning, so it is refused.
pub fn validate_thresholds(warning: Option<u64>, critical: Option<u64>) -> Result<(), String> {
    for value in [warning, critical].into_iter().flatten() {
        if value > MAX_THRESHOLD_GB {
            return Err(format!(
                "a disk threshold can be at most {MAX_THRESHOLD_GB} GB"
            ));
        }
    }
    let warning = warning.unwrap_or(DEFAULT_WARNING_FREE_GB);
    let critical = critical.unwrap_or(DEFAULT_CRITICAL_FREE_GB);
    if warning != 0 && critical > warning {
        return Err(format!(
            "the critical threshold ({critical} GB) must not be above the warning one ({warning} GB)"
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Ok,
    Warning,
    Critical,
}

/// One volume's space, named by the path it was asked about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Volume {
    pub path: PathBuf,
    pub available_bytes: u64,
    pub total_bytes: u64,
    #[serde(skip)]
    device: u64,
}

impl Volume {
    #[cfg(test)]
    pub fn for_test(path: &str, available_bytes: u64, device: u64) -> Self {
        Self {
            path: PathBuf::from(path),
            available_bytes,
            total_bytes: available_bytes * 2,
            device,
        }
    }
}

/// The space on the volume holding `path`. A path that doesn't exist yet (a
/// workspace folder about to be made) is measured at its nearest existing
/// ancestor, which is the volume it will land on.
pub fn volume_of(path: &Path) -> std::io::Result<Volume> {
    let existing = path
        .ancestors()
        .find(|p| p.exists())
        .unwrap_or_else(|| Path::new("/"));
    let device = std::fs::metadata(existing)?.dev();
    let c_path = CString::new(existing.as_os_str().as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is a valid NUL-terminated string and `stat` a
    // writable statvfs the call fills in.
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let block = stat.f_frsize as u64;
    Ok(Volume {
        path: path.to_path_buf(),
        // `f_bavail`, not `f_bfree`: what a non-root process like an agent's
        // build can still write.
        available_bytes: (stat.f_bavail as u64).saturating_mul(block),
        total_bytes: (stat.f_blocks as u64).saturating_mul(block),
        device,
    })
}

/// The volumes holding `paths`, one entry per volume (the first path naming
/// it). A path that can't be measured is logged and left out, so a missing
/// folder never blocks a session on its own.
pub fn volumes_of(paths: &[PathBuf]) -> Vec<Volume> {
    let mut volumes: Vec<Volume> = Vec::new();
    for path in paths {
        match volume_of(path) {
            Ok(volume) if volumes.iter().any(|v| v.device == volume.device) => {}
            Ok(volume) => volumes.push(volume),
            Err(e) => tracing::warn!("couldn't read free space for {}: {e}", path.display()),
        }
    }
    volumes
}

/// The volume with the least free space, which is the one that decides.
pub fn tightest(volumes: &[Volume]) -> Option<&Volume> {
    volumes.iter().min_by_key(|v| v.available_bytes)
}

/// The refusal a new agent session gets while any of `volumes` is under the
/// critical threshold, or `None` when it may start.
pub fn critical_refusal(volumes: &[Volume], thresholds: Thresholds) -> Option<String> {
    let volume = tightest(volumes)?;
    (thresholds.level(volume.available_bytes) == Level::Critical).then(|| {
        format!(
            "Not starting an agent session: only {} free on the disk holding {} (Yarvis stops \
             starting agent sessions below {}). Free some space, for example by cleaning the \
             build folders of archived or merged workspaces under Settings → Repositories → \
             Disk space, then try again.",
            format_gb(volume.available_bytes),
            volume.path.display(),
            format_gb(thresholds.critical_bytes),
        )
    })
}

/// Bytes as GB with one decimal, the unit the thresholds are set in.
pub fn format_gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / BYTES_PER_GB as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = BYTES_PER_GB;

    #[test]
    fn levels_follow_the_thresholds() {
        let t = Thresholds::from_gb(50, 10);
        assert_eq!(t.level(60 * GB), Level::Ok);
        assert_eq!(t.level(50 * GB), Level::Ok);
        assert_eq!(t.level(50 * GB - 1), Level::Warning);
        assert_eq!(t.level(10 * GB - 1), Level::Critical);
    }

    #[test]
    fn a_zero_threshold_turns_its_check_off() {
        let t = Thresholds::from_gb(0, 0);
        assert_eq!(t.level(0), Level::Ok);
    }

    #[test]
    fn unset_settings_use_the_defaults() {
        let t = Thresholds::from_settings(&Settings::default());
        assert_eq!(
            t,
            Thresholds::from_gb(DEFAULT_WARNING_FREE_GB, DEFAULT_CRITICAL_FREE_GB)
        );
    }

    #[test]
    fn validation_refuses_critical_above_warning_and_huge_values() {
        assert!(validate_thresholds(None, None).is_ok());
        assert!(validate_thresholds(Some(20), Some(20)).is_ok());
        assert!(validate_thresholds(Some(20), Some(21)).is_err());
        // Against the default warning of 100.
        assert!(validate_thresholds(None, Some(120)).is_err());
        // A warning of zero is off, so any critical goes.
        assert!(validate_thresholds(Some(0), Some(30)).is_ok());
        assert!(validate_thresholds(Some(MAX_THRESHOLD_GB + 1), Some(0)).is_err());
    }

    #[test]
    fn the_tightest_volume_decides_the_refusal() {
        let volumes = [
            Volume::for_test("/Users/me/dev/yarvis-workspaces", 200 * GB, 1),
            Volume::for_test("/private/tmp", 5 * GB, 2),
        ];
        let refusal = critical_refusal(&volumes, Thresholds::from_gb(50, 10)).unwrap();
        assert!(refusal.contains("only 5.0 GB free"), "{refusal}");
        assert!(refusal.contains("/private/tmp"), "{refusal}");
        assert!(refusal.contains("below 10.0 GB"), "{refusal}");
        assert_eq!(critical_refusal(&volumes, Thresholds::from_gb(50, 4)), None);
        assert_eq!(critical_refusal(&[], Thresholds::from_gb(50, 10)), None);
    }

    #[test]
    fn volumes_of_names_each_volume_once() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let missing = dir.path().join("not-yet/made");
        std::fs::create_dir(&a).unwrap();
        let volumes = volumes_of(&[a.clone(), missing]);
        assert_eq!(volumes.len(), 1);
        assert_eq!(volumes[0].path, a);
        assert!(volumes[0].total_bytes >= volumes[0].available_bytes);
        assert!(volumes[0].total_bytes > 0);
    }
}
