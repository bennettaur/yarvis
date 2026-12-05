//! The discovery files each running Yarvis server writes, one per process
//! (`browser::discovery`). The folder and the fields here must match it.

use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    pub name: String,
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

/// What the server mints (`session_tokens::random_token`): 32 random bytes as hex.
fn is_token(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `None` for anything that isn't a usable entry, so one bad file can't stop
/// the rest. The host sends `token` in an Authorization header to `port` on
/// 127.0.0.1, so both are held to exactly what a server writes: a token of
/// any other shape could carry extra header text, and a privileged port is
/// never one a server was given.
pub fn parse_instance(value: &Value) -> Option<Instance> {
    let name = value.get("name")?.as_str()?;
    let token = value.get("token")?.as_str().filter(|t| is_token(t))?;
    let port = value
        .get("port")?
        .as_u64()
        .filter(|p| (1024..65536).contains(p))?;
    let pid = value.get("pid")?.as_u64().filter(|p| *p > 0)?;
    Some(Instance {
        name: name.chars().take(64).collect(),
        port: u16::try_from(port).ok()?,
        token: token.to_string(),
        pid: u32::try_from(pid).ok()?,
    })
}

/// Whether a discovery file (or the folder holding it) can be trusted to
/// point the host somewhere: it must belong to this user and be writable by
/// no one else. Otherwise another account on the machine could plant a file
/// that sends the extension's page reads to a port it is listening on. The
/// server creates the folder 0700 and each file 0600.
pub fn owned_by_me(uid: u32, mode: u32, my_uid: u32) -> bool {
    uid == my_uid && mode & 0o022 == 0
}

/// A server's entry is well under this; anything bigger isn't one.
const MAX_ENTRY_BYTES: u64 = 4096;

/// Reads a discovery file only if `owned_by_me` passes for that same file.
/// The check and the read go through one open handle, so the file can't be
/// swapped between them, and a symlink in its place is refused rather than
/// followed. `O_NONBLOCK` keeps a FIFO named like an entry from holding the
/// open forever, which would stall every later rescan; it changes nothing for
/// a regular file. `Ok(None)` when it isn't a regular file this user can trust.
pub fn read_trusted_entry(path: &Path, my_uid: u32) -> std::io::Result<Option<Instance>> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.len() > MAX_ENTRY_BYTES
        || !owned_by_me(meta.uid(), meta.mode(), my_uid)
    {
        return Ok(None);
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| parse_instance(&value)))
}

/// This process's user id.
pub fn my_uid() -> u32 {
    // SAFETY: getuid has no preconditions and can't fail.
    unsafe { libc::getuid() }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use serde_json::json;

    use super::*;

    fn token() -> String {
        "a".repeat(64)
    }

    fn entry() -> Value {
        json!({ "name": "main", "port": 8765, "token": token(), "pid": 42 })
    }

    fn instance() -> Instance {
        Instance {
            name: "main".into(),
            port: 8765,
            token: token(),
            pid: 42,
        }
    }

    fn with(key: &str, value: Value) -> Value {
        let mut entry = entry();
        entry[key] = value;
        entry
    }

    mod parse_instance {
        use super::*;

        #[test]
        fn accepts_a_complete_entry() {
            assert_eq!(super::super::parse_instance(&entry()), Some(instance()));
        }

        #[test]
        fn refuses_an_entry_with_a_bad_port_pid_or_missing_field() {
            let parse = super::super::parse_instance;
            assert_eq!(
                parse(&json!({ "name": "a", "port": 0, "token": token(), "pid": 1 })),
                None
            );
            assert_eq!(
                parse(&json!({ "name": "a", "port": 70000, "token": token(), "pid": 1 })),
                None
            );
            assert_eq!(
                parse(&json!({ "name": "a", "port": 1, "token": token(), "pid": -1 })),
                None
            );
            assert_eq!(
                parse(&json!({ "port": 1, "token": token(), "pid": 1 })),
                None
            );
            assert_eq!(parse(&Value::Null), None);
        }
    }

    mod parse_instance_tokens_and_ports {
        use super::*;

        #[test]
        fn refuses_a_token_that_isnt_what_a_server_mints() {
            let parse = super::super::parse_instance;
            assert_eq!(parse(&with("token", json!("short"))), None);
            assert_eq!(
                parse(&with("token", json!(format!("{}\r\nX-Evil: 1", token())))),
                None
            );
            assert_eq!(parse(&with("token", json!("A".repeat(64)))), None);
        }

        #[test]
        fn refuses_a_privileged_port() {
            let parse = super::super::parse_instance;
            assert_eq!(parse(&with("port", json!(80))), None);
            assert!(parse(&with("port", json!(1024))).is_some());
        }
    }

    mod owned_by_me {
        #[test]
        fn trusts_only_this_users_files_that_no_one_else_can_write() {
            let owned = super::super::owned_by_me;
            assert!(owned(501, 0o100600, 501));
            assert!(owned(501, 0o40700, 501));
            assert!(!owned(502, 0o100600, 501));
            assert!(!owned(501, 0o100620, 501));
            assert!(!owned(501, 0o100602, 501));
        }
    }

    mod read_trusted_entry {
        use super::*;

        fn file(dir: &Path, mode: u32) -> std::path::PathBuf {
            let path = dir.join("main-42.json");
            std::fs::write(&path, entry().to_string()).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        }

        #[test]
        fn reads_a_file_only_this_user_can_write() {
            let dir = tempfile::tempdir().unwrap();
            let path = file(dir.path(), 0o600);
            assert_eq!(
                super::super::read_trusted_entry(&path, my_uid()).unwrap(),
                Some(instance())
            );
        }

        #[test]
        fn ignores_a_file_others_can_write() {
            let dir = tempfile::tempdir().unwrap();
            let path = file(dir.path(), 0o666);
            assert_eq!(
                super::super::read_trusted_entry(&path, my_uid()).unwrap(),
                None
            );
        }

        #[test]
        fn refuses_a_symlink_in_place_of_the_file() {
            let dir = tempfile::tempdir().unwrap();
            let target = file(dir.path(), 0o600);
            let link = dir.path().join("link.json");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let error = super::super::read_trusted_entry(&link, my_uid()).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(libc::ELOOP));
        }

        #[test]
        fn skips_a_fifo_named_like_an_entry_instead_of_waiting_on_it() {
            let dir = tempfile::tempdir().unwrap();
            let fifo = dir.path().join("main-1.json");
            let c_path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
            // SAFETY: a valid NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
            assert_eq!(
                super::super::read_trusted_entry(&fifo, my_uid()).unwrap(),
                None
            );
        }

        #[test]
        fn skips_a_file_too_big_to_be_an_entry() {
            let dir = tempfile::tempdir().unwrap();
            let path = file(dir.path(), 0o600);
            std::fs::write(&path, " ".repeat(5000)).unwrap();
            assert_eq!(
                super::super::read_trusted_entry(&path, my_uid()).unwrap(),
                None
            );
        }
    }
}
