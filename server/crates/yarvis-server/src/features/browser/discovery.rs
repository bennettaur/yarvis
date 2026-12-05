//! The session listener's port is picked fresh each launch, so the native host
//! can't be configured with it. Each running instance writes its own file in
//! `~/.yarvis/browser/instances/` (name, port, the bridge's scoped token and
//! its pid), readable by the user alone, and the host connects to every live
//! one. Nothing about the browser is singular to the machine, so every
//! instance writes one, not just the one that owns background work.
//!
//! Ported from `sidecar/src/browser/discovery.ts`.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::AppState;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceDiscovery {
    pub name: String,
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

/// The folder the host reads too; `host::instances` uses the same one.
pub fn instances_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("YARVIS_BROWSER_INSTANCES_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME").unwrap_or_default();
    PathBuf::from(home)
        .join(".yarvis")
        .join("browser")
        .join("instances")
}

/// Instance names are free text and two processes can share one, so the pid
/// keeps each file its own.
pub fn instance_file_name(name: &str, pid: u32) -> String {
    let mut slug = String::new();
    let mut in_run = false;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
            slug.push(c);
            in_run = false;
        } else if !in_run {
            // A run of other characters becomes one dash.
            slug.push('-');
            in_run = true;
        }
    }
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "instance" } else { slug };
    format!("{slug}-{pid}.json")
}

/// Whether `pid` is a running process. Signal 0 checks without touching it.
pub fn alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: kill with signal 0 sends nothing; it only reports whether the
    // process exists and may be signalled.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// A killed server never gets to remove its file, so each instance clears out
/// the files of processes that are gone when it starts.
fn sweep_dead_entries(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        // Unreadable or mid-write: leave it for whoever owns it.
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let pid = value.get("pid").and_then(serde_json::Value::as_u64);
        if let Some(pid) = pid.and_then(|p| u32::try_from(p).ok())
            && pid > 0
            && !alive(pid)
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Writes `entry` into `dir`, readable by the user alone, and returns its path.
pub fn write_entry(dir: &Path, entry: &InstanceDiscovery) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    sweep_dead_entries(dir);
    let path = dir.join(instance_file_name(&entry.name, entry.pid));
    // Written aside and renamed in, so the host never reads half a file.
    let temp = path.with_extension("json.tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)?;
    // `mode` only applies when the file is created; an older file keeps its bits.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(&serde_json::to_vec(entry).map_err(std::io::Error::other)?)?;
    drop(file);
    std::fs::rename(&temp, &path)?;
    Ok(path)
}

/// Removes this instance's file when dropped, so the extension's popup stops
/// listing it after a clean exit. A killed server leaves it behind; the host
/// skips it once the pid is gone and the next instance to start deletes it.
#[must_use = "the file is removed when this is dropped"]
pub struct DiscoveryFile {
    path: PathBuf,
}

impl DiscoveryFile {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DiscoveryFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Writes this instance's discovery file, naming the loopback `port` its
/// `/browser` routes are served on.
pub fn write_for(state: &AppState, port: u16) -> std::io::Result<DiscoveryFile> {
    let entry = InstanceDiscovery {
        name: state.instance.name.clone(),
        port,
        token: state.session_tokens.browser.clone(),
        pid: std::process::id(),
    };
    let path = write_entry(&instances_dir(), &entry)?;
    Ok(DiscoveryFile { path })
}

/// Called before the app's migrations. The file names the port of the
/// loopback listener that serves `/browser`, which `features::session_router`
/// gets only at cutover; until then the sidecar serves those routes and writes
/// its own file with its own token. Writing one here would list an instance
/// the host can't authenticate to, so this writes nothing yet.
// cutover: call `write_for(state, session_port)` once the session listener
// binds, and hold the returned `DiscoveryFile` until shutdown.
pub async fn write(_state: &AppState) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> InstanceDiscovery {
        // A live pid, so the sweep that runs on every write leaves these alone.
        InstanceDiscovery {
            name: "main".into(),
            port: 4321,
            token: "tok".into(),
            pid: std::process::id(),
        }
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    mod write_discovery {
        use super::*;

        #[test]
        fn writes_one_file_per_instance_where_only_the_user_can_read_it() {
            let temp = tempfile::tempdir().unwrap();
            let instances = temp.path().join("nested").join("instances");
            let path = write_entry(&instances, &entry()).unwrap();
            let other = InstanceDiscovery {
                name: "my-branch".into(),
                port: 5555,
                ..entry()
            };
            write_entry(&instances, &other).unwrap();
            let pid = std::process::id();

            assert_eq!(path, instances.join(format!("main-{pid}.json")));
            let read: InstanceDiscovery =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(read, entry());
            assert_eq!(mode(&path), 0o600);
            let other_path = instances.join(format!("my-branch-{pid}.json"));
            let read: InstanceDiscovery =
                serde_json::from_slice(&std::fs::read(other_path).unwrap()).unwrap();
            assert_eq!(read.port, 5555);
        }

        #[test]
        fn tightens_a_file_left_readable_by_an_earlier_version() {
            let temp = tempfile::tempdir().unwrap();
            let instances = temp.path().join("instances");
            std::fs::create_dir_all(&instances).unwrap();
            let path = instances.join(format!("main-{}.json", std::process::id()));
            std::fs::write(&path, "{}").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

            write_entry(&instances, &entry()).unwrap();

            assert_eq!(mode(&path), 0o600);
        }

        #[test]
        fn removes_the_file_when_the_guard_drops() {
            let temp = tempfile::tempdir().unwrap();
            let path = write_entry(temp.path(), &entry()).unwrap();
            drop(DiscoveryFile { path: path.clone() });
            assert!(!path.exists());
        }
    }

    mod write_discovery_sweep {
        use super::*;

        #[test]
        fn deletes_the_file_of_an_instance_whose_process_is_gone() {
            let temp = tempfile::tempdir().unwrap();
            let instances = temp.path().join("instances");
            std::fs::create_dir_all(&instances).unwrap();
            // A pid this high is never handed out, so it stands in for a dead process.
            let stale = instances.join("old-999999.json");
            let dead = InstanceDiscovery {
                pid: 999_999,
                ..entry()
            };
            std::fs::write(&stale, serde_json::to_vec(&dead).unwrap()).unwrap();

            write_entry(&instances, &entry()).unwrap();

            assert!(!stale.exists());
        }
    }

    mod instance_file_name {
        #[test]
        fn slugs_the_name_and_keeps_processes_that_share_one_apart() {
            assert_eq!(
                super::super::instance_file_name("migration-test", 7),
                "migration-test-7.json"
            );
            assert_eq!(
                super::super::instance_file_name("My Branch/../x", 7),
                "my-branch-x-7.json"
            );
            assert_eq!(
                super::super::instance_file_name("///", 7),
                "instance-7.json"
            );
            assert_ne!(
                super::super::instance_file_name("main", 1),
                super::super::instance_file_name("main", 2)
            );
        }
    }
}
