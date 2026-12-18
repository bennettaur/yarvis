//! Checks a repo layer after its setup script ran as root, so that script
//! can't leave a way for the builder to become root or the bridge's user.
//!
//! It runs as this program because it is static and comes from the base
//! image (a bind mount over whatever the setup left), so the setup's
//! changes to the shell, the loader or the libraries can't reach it.
//!
//! - `bridge image-users` prints the builder's and the bridge's account lines,
//!   which the base image keeps in `/opt/yarvis/users`.
//! - `bridge seal-layer <users file>` refuses a layer with an
//!   `/etc/ld.so.preload`, changed account lines, a sudoers rule for either
//!   user, a device node outside `/dev`, or a system folder or account file
//!   that isn't root's alone; removes `/etc/sudoers.d`'s entries and
//!   `/opt/yarvis`; and strips setuid and setgid bits and file capabilities
//!   from every file on the root filesystem. Builders never need to escalate.
//!
//! Yarvis starts the bridge and the builder by these numeric ids, never by
//! name, so what `/etc/passwd` says at run time doesn't matter.

use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

const USERS: [&str; 2] = ["builder", "yarvis-bridge"];
/// The builder's uid and gid, pinned in the base image.
pub const BUILDER_ID: &str = "1000:1000";
/// The bridge's uid and gid, pinned in the base image.
pub const BRIDGE_ID: &str = "999:999";
/// What only root may change: a writer of any of these could give the
/// builder another account or replace the bridge.
const ROOTS_ONLY: [(&str, bool); 11] = [
    ("/", true),
    ("/etc", true),
    ("/etc/passwd", true),
    ("/etc/group", true),
    ("/etc/shadow", false),
    ("/etc/sudoers", false),
    ("/etc/sudoers.d", false),
    ("/opt", true),
    ("/usr", true),
    ("/usr/local", true),
    ("/usr/local/bin", true),
];
/// Where the layer mounts the base image's `/opt/yarvis`; never walked or
/// changed.
pub const BASE_MOUNT: &str = "/mnt/yarvis-base";

/// The lines of `/etc/passwd` and `/etc/group` that decide who the builder
/// and the bridge's user are: their own entries, anything sharing their uid
/// or primary gid, and every group either is a member of. Sorted, so it
/// compares as text.
pub fn account_lines(passwd: &str, group: &str) -> Vec<String> {
    let fields = |line: &str| line.split(':').map(str::to_string).collect::<Vec<_>>();
    let mut ids = Vec::new();
    let mut gids = Vec::new();
    for line in passwd.lines() {
        let f = fields(line);
        if f.len() > 3 && USERS.contains(&f[0].trim()) {
            ids.push(f[2].clone());
            gids.push(f[3].clone());
        }
    }
    let mut lines = Vec::new();
    for line in passwd.lines() {
        let f = fields(line);
        if USERS.contains(&f[0].trim()) || f.get(2).is_some_and(|uid| ids.contains(uid)) {
            lines.push(format!("passwd:{line}"));
        }
    }
    for line in group.lines() {
        let f = fields(line);
        let member = f
            .get(3)
            .is_some_and(|m| m.split(',').any(|m| USERS.contains(&m.trim())));
        if USERS.contains(&f[0].trim()) || f.get(2).is_some_and(|g| gids.contains(g)) || member {
            lines.push(format!("group:{line}"));
        }
    }
    lines.sort();
    lines
}

fn current_account_lines() -> Result<Vec<String>, String> {
    let read = |path| fs::read_to_string(path).map_err(|e| format!("can't read {path}: {e}"));
    Ok(account_lines(&read("/etc/passwd")?, &read("/etc/group")?))
}

/// Prints the account lines, for the base image to keep.
pub fn print_users() -> Result<(), String> {
    for line in current_account_lines()? {
        println!("{line}");
    }
    Ok(())
}

/// A sudoers line that could give either user anything: one naming them,
/// their uid or gid, or `ALL` as the user, or an include of anything but
/// `/etc/sudoers.d` (whose entries are removed).
pub fn sudoers_grant(sudoers: &str, ids: &[String]) -> Option<String> {
    for line in sudoers.lines().map(str::trim) {
        let include = ["#include", "@include"]
            .iter()
            .any(|word| line.starts_with(word));
        if include {
            let mut words = line.split_whitespace();
            let directive = words.next().unwrap_or_default();
            let ok = directive.ends_with("includedir")
                && words.next() == Some("/etc/sudoers.d")
                && words.next().is_none();
            if !ok {
                return Some(line.to_string());
            }
            continue;
        }
        let comment = line.starts_with('#') && !line[1..].starts_with(|c: char| c.is_ascii_digit());
        if line.is_empty() || comment || line.starts_with("Defaults") {
            continue;
        }
        let tokens: Vec<&str> = line
            .split(|c: char| c.is_whitespace() || c == ',' || c == '=')
            .filter(|t| !t.is_empty())
            .collect();
        let names = |t: &str| {
            let t = t.trim_start_matches(['%', '#', '!', '+']);
            USERS.contains(&t) || ids.iter().any(|id| id == t)
        };
        if tokens.first() == Some(&"ALL") || tokens.iter().any(|t| names(t)) {
            return Some(line.to_string());
        }
    }
    None
}

/// Why `path` isn't root's alone: a link, another owner, or group or other
/// write.
pub fn not_roots_alone(path: &str, meta: &fs::Metadata) -> Option<String> {
    if meta.file_type().is_symlink() {
        Some(format!("made {path} a link"))
    } else if meta.uid() != 0 {
        Some(format!("gave {path} to uid {}", meta.uid()))
    } else if meta.mode() & 0o022 != 0 {
        Some(format!(
            "made {path} writable by others ({:o})",
            meta.mode() & 0o7777
        ))
    } else {
        None
    }
}

/// Seals a layer after its root setup. Read the module doc for what it does.
pub fn seal_layer(users_file: &Path) -> Result<(), String> {
    for (path, required) in ROOTS_ONLY {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if let Some(why) = not_roots_alone(path, &meta) {
                    return Err(why);
                }
            }
            Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("left {path} unreadable: {e}")),
        }
    }
    if fs::symlink_metadata("/etc/ld.so.preload").is_ok() {
        return Err("left an /etc/ld.so.preload".into());
    }
    let expected = fs::read_to_string(users_file)
        .map_err(|e| format!("can't read {}: {e}", users_file.display()))?;
    let found = current_account_lines()?;
    if expected.lines().collect::<Vec<_>>() != found {
        return Err(format!(
            "changed the builder's or the bridge's account; expected\n{expected}found\n{}",
            found.join("\n")
        ));
    }
    let ids: Vec<String> = found
        .iter()
        .filter_map(|line| line.strip_prefix("passwd:"))
        .flat_map(|line| line.split(':').skip(2).take(2).map(str::to_string))
        .collect();
    // Checked above to be a real folder of root's, if it's there at all.
    if let Ok(entries) = fs::read_dir("/etc/sudoers.d") {
        for entry in entries.flatten() {
            let path = entry.path();
            let removed = match entry.file_type() {
                Ok(kind) if kind.is_dir() => fs::remove_dir_all(&path),
                _ => fs::remove_file(&path),
            };
            removed.map_err(|e| format!("can't remove {}: {e}", path.display()))?;
        }
    }
    match fs::read_to_string("/etc/sudoers") {
        Ok(sudoers) => {
            if let Some(line) = sudoers_grant(&sudoers, &ids) {
                return Err(format!("left a sudoers rule for the builder: {line}"));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("can't read /etc/sudoers: {e}")),
    }
    // The base image's copy goes back in after this.
    if fs::symlink_metadata("/opt/yarvis").is_ok() {
        remove_any(Path::new("/opt/yarvis"))?;
    }
    strip_privileges(Path::new("/"), &[Path::new(BASE_MOUNT)])
}

fn remove_any(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let removed = if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    removed.map_err(|e| format!("can't remove {}: {e}", path.display()))
}

/// Clears setuid and setgid bits and file capabilities on every regular file
/// under `root`, without following links, and refuses a block or character
/// device outside `root`'s `dev`. Folders on other filesystems (`/proc`,
/// `/sys`, `/dev`, mounts) and `skip` aren't entered; files are always
/// checked.
pub fn strip_privileges(root: &Path, skip: &[&Path]) -> Result<(), String> {
    let device = fs::symlink_metadata(root)
        .map_err(|e| format!("{}: {e}", root.display()))?
        .dev();
    let mut folders: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries =
            fs::read_dir(&folder).map_err(|e| format!("can't list {}: {e}", folder.display()))?;
        for entry in entries {
            let path = entry
                .map_err(|e| format!("can't list {}: {e}", folder.display()))?
                .path();
            let meta =
                fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            if skip.contains(&path.as_path()) {
                continue;
            }
            let kind = meta.file_type();
            if meta.is_dir() {
                if meta.dev() == device {
                    folders.push(path);
                }
            } else if kind.is_block_device() || kind.is_char_device() {
                if !path.starts_with(root.join("dev")) {
                    return Err(format!("left a device node at {}", path.display()));
                }
            } else if meta.is_file() {
                let mode = meta.permissions().mode();
                if mode & 0o6000 != 0 {
                    fs::set_permissions(&path, fs::Permissions::from_mode(mode & !0o6000))
                        .map_err(|e| format!("can't clear setuid on {}: {e}", path.display()))?;
                }
                drop_capabilities(&path)?;
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn drop_capabilities(path: &Path) -> Result<(), String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let name = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("{} has a NUL in its name", path.display()))?;
    let attribute = c"security.capability";
    // Looked for first, so a file on a read-only mount without one is fine.
    // SAFETY: both strings are NUL-terminated and outlive the calls; a null
    // buffer of size 0 only asks for the value's size.
    let size =
        unsafe { libc::lgetxattr(name.as_ptr(), attribute.as_ptr(), std::ptr::null_mut(), 0) };
    if size < 0 {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENODATA) | Some(libc::ENOTSUP) => Ok(()),
            _ => Err(format!(
                "can't read capabilities on {}: {error}",
                path.display()
            )),
        };
    }
    // SAFETY: as above.
    let result = unsafe { libc::lremovexattr(name.as_ptr(), attribute.as_ptr()) };
    if result == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    Err(format!(
        "can't clear capabilities on {}: {error}",
        path.display()
    ))
}

/// Only Linux has file capabilities; this runs elsewhere only in tests.
#[cfg(not(target_os = "linux"))]
fn drop_capabilities(_: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\
        builder:x:1000:1000::/home/builder:/bin/bash\n\
        yarvis-bridge:x:999:999::/nonexistent:/usr/sbin/nologin\n\
        other:x:1001:1001::/home/other:/bin/sh\n";
    const GROUP: &str = "root:x:0:\nsudo:x:27:\nbuilder:x:1000:\nyarvis-bridge:x:999:\n";

    #[test]
    fn account_lines_notice_every_way_to_change_who_the_users_are() {
        let base = account_lines(PASSWD, GROUP);
        assert_eq!(base.len(), 4, "{base:?}");
        let changed = [
            (
                PASSWD.replace("builder:x:1000:1000", "builder:x:0:0"),
                GROUP.to_string(),
            ),
            (
                PASSWD.replace("other:x:1001", "other:x:999"),
                GROUP.to_string(),
            ),
            (
                PASSWD.to_string(),
                GROUP.replace("sudo:x:27:", "sudo:x:27:builder"),
            ),
            (
                PASSWD.to_string(),
                GROUP.replace("root:x:0:", "root:x:0:other,yarvis-bridge"),
            ),
            (PASSWD.to_string(), format!("{GROUP}staff:x:1000:\n")),
            (
                PASSWD.to_string(),
                GROUP.replace("root:x:0:", "root:x:0: builder"),
            ),
            (
                PASSWD.to_string(),
                GROUP.replace("sudo:x:27:", "sudo:x:27:other,yarvis-bridge "),
            ),
        ];
        for (passwd, group) in changed {
            assert_ne!(account_lines(&passwd, &group), base, "{passwd}{group}");
        }
        // A user that has nothing to do with either doesn't count.
        let added = format!("{PASSWD}new:x:1002:1002::/:/bin/sh\n");
        assert_eq!(account_lines(&added, GROUP), base);
    }

    #[test]
    fn sudoers_rules_for_the_builder_are_found() {
        let ids = ["1000".to_string(), "1000".to_string()];
        let debian = "# comment\nDefaults env_reset\nroot ALL=(ALL:ALL) ALL\n\
            %sudo ALL=(ALL:ALL) ALL\n@includedir /etc/sudoers.d\n";
        assert_eq!(sudoers_grant(debian, &ids), None);
        for rule in [
            "builder ALL=(ALL) NOPASSWD: ALL",
            "%builder ALL=(ALL) ALL",
            "#1000 ALL=(ALL) ALL",
            "ALL ALL=(ALL) NOPASSWD: ALL",
            "User_Alias X = root, builder",
            "root, yarvis-bridge ALL=(ALL) ALL",
            "@include /tmp/x",
            "#includedir /etc/elsewhere",
        ] {
            let sudoers = format!("{debian}{rule}\n");
            assert!(sudoers_grant(&sudoers, &ids).is_some(), "{rule}");
        }
    }

    #[test]
    fn system_paths_must_be_roots_alone() {
        let root = std::env::temp_dir().join(format!("yarvis-owned-{}", std::process::id()));
        fs::write(&root, "x").unwrap();
        let meta = fs::symlink_metadata(&root).unwrap();
        let mine = meta.uid() != 0;
        let why = not_roots_alone("/etc/passwd", &meta);
        assert_eq!(why.is_some(), mine, "{why:?}");
        if mine {
            assert!(why.unwrap().contains("gave /etc/passwd to uid"));
        }
        let link = root.with_extension("link");
        std::os::unix::fs::symlink("/etc", &link).unwrap();
        let why = not_roots_alone("/etc", &fs::symlink_metadata(&link).unwrap()).unwrap();
        assert!(why.contains("a link"), "{why}");
        // Root-owned and not writable by others: /usr on any Unix.
        assert_eq!(
            not_roots_alone("/usr", &fs::symlink_metadata("/usr").unwrap()),
            None
        );
        fs::remove_file(&root).unwrap();
        fs::remove_file(&link).unwrap();
    }

    #[test]
    fn setuid_and_setgid_bits_are_cleared_without_following_links() {
        let root = std::env::temp_dir().join(format!("yarvis-seal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin/deep")).unwrap();
        fs::create_dir_all(root.join("skipped")).unwrap();
        let outside = std::env::temp_dir().join(format!("yarvis-seal-out-{}", std::process::id()));
        fs::write(&outside, "x").unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o4755)).unwrap();
        for (path, mode) in [
            ("bin/su", 0o4755),
            ("bin/deep/g", 0o2711),
            ("bin/plain", 0o755),
        ] {
            fs::write(root.join(path), "x").unwrap();
            fs::set_permissions(root.join(path), fs::Permissions::from_mode(mode)).unwrap();
        }
        fs::write(root.join("skipped/s"), "x").unwrap();
        fs::set_permissions(root.join("skipped/s"), fs::Permissions::from_mode(0o4755)).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("bin/link")).unwrap();

        strip_privileges(&root, &[&root.join("skipped")]).unwrap();

        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&root.join("bin/su")), 0o755);
        assert_eq!(mode(&root.join("bin/deep/g")), 0o711);
        assert_eq!(mode(&root.join("bin/plain")), 0o755);
        assert_eq!(mode(&root.join("skipped/s")), 0o4755);
        assert_eq!(mode(&outside), 0o4755);
        fs::remove_dir_all(&root).unwrap();
        fs::remove_file(&outside).unwrap();
    }
}
