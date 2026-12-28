//! Starts Monty under macOS Seatbelt. Monty's own sandbox is its interpreter,
//! so a program that broke out of it would otherwise run as the user.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::TempDir;
use tokio::process::Command;

use crate::RunError;

/// The only worker version this build talks to.
pub const MONTY_VERSION: &str = "1.7.0";

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Guards against a file at the worker's path that never answers.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// Denies everything but starting `program` and reading it and the system
/// libraries: no network, no other file, no other process.
fn profile(program: &str) -> String {
    format!(
        r#"(version 1)
(deny default)
(allow process-exec (literal "{program}"))
(allow file-read*
  (literal "{program}")
  (literal "/")
  (subpath "/usr/lib")
  (subpath "/System/Library")
  (literal "/dev/null")
  (literal "/dev/urandom"))
(allow sysctl-read)
"#
    )
}

/// A script that starts one program in the sandbox. The pool takes a program's
/// path and no arguments, so the sandbox has to be part of that program.
pub(crate) struct Launcher {
    /// Holds the script and its profile, and removes them on drop.
    _folder: TempDir,
    pub(crate) script: PathBuf,
}

impl Launcher {
    pub(crate) fn new(program: &Path) -> Result<Self, RunError> {
        if !cfg!(target_os = "macos") {
            return Err(RunError::Worker("code mode runs only on macOS".into()));
        }
        let program = std::fs::canonicalize(program)
            .map_err(|_| RunError::NotInstalled(program.to_path_buf()))?;
        let failed = |e: std::io::Error| {
            RunError::Worker(format!("couldn't write the sandbox launcher: {e}"))
        };
        let folder = tempfile::Builder::new()
            .prefix("yarvis-code-mode-")
            .tempdir()
            .map_err(failed)?;
        let profile_path = folder.path().join("worker.sb");
        let script = folder.path().join("worker");
        let (program, profile_arg) = (quotable(&program)?, quotable(&profile_path)?);
        std::fs::write(&profile_path, profile(program)).map_err(failed)?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&script)
            .and_then(|mut file| {
                write!(
                    file,
                    "#!/bin/sh\nexec {SANDBOX_EXEC} -f '{profile_arg}' '{program}' \"$@\"\n"
                )
            })
            .map_err(failed)?;
        Ok(Self {
            _folder: folder,
            script,
        })
    }

    /// Starts `program` as it is, for tests of what a program does that need no
    /// sandbox.
    #[cfg(test)]
    pub(crate) fn unsandboxed(program: &Path) -> Self {
        Self {
            _folder: tempfile::tempdir().unwrap(),
            script: program.to_path_buf(),
        }
    }

    /// Fails unless the program is the Monty this build expects and the
    /// sandbox can be applied.
    pub(crate) async fn check_version(&self) -> Result<(), RunError> {
        let output = Command::new(&self.script)
            .arg("--version")
            .env_clear()
            .kill_on_drop(true)
            .output();
        let output = tokio::time::timeout(VERSION_TIMEOUT, output)
            .await
            .map_err(|_| RunError::Worker("Monty didn't answer when asked its version".into()))?
            .map_err(|e| RunError::Worker(format!("couldn't start Monty: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(RunError::Worker(format!(
                "couldn't start Monty in its sandbox: {}",
                stderr.trim()
            )));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let found = stdout.split_whitespace().last().unwrap_or("unknown");
        if found != MONTY_VERSION {
            return Err(RunError::WrongVersion(found.to_string()));
        }
        Ok(())
    }
}

/// `path` as text that is safe inside both quotes the launcher uses.
fn quotable(path: &Path) -> Result<&str, RunError> {
    path.to_str()
        .filter(|p| !p.contains(['"', '\'', '\\']) && !p.contains(char::is_control))
        .ok_or_else(|| {
            RunError::Worker(format!(
                "the path {} has a character the sandbox can't take",
                path.display()
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_a_path_that_could_end_a_quote() {
        for path in ["/a'b", "/a\"b", "/a\\b", "/a\nb"] {
            assert!(quotable(Path::new(path)).is_err(), "{path:?}");
        }
        assert_eq!(quotable(Path::new("/a b/c")).unwrap(), "/a b/c");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn says_when_monty_isnt_installed() {
        let missing = Path::new("/nowhere/monty");
        assert!(matches!(
            Launcher::new(missing),
            Err(RunError::NotInstalled(path)) if path == missing
        ));
    }
}

/// These need a Mac and a real worker, and can't run inside another Seatbelt
/// sandbox. CI's macOS job runs them; elsewhere they are reported as ignored.
#[cfg(test)]
mod seatbelt_tests {
    use std::net::TcpListener;

    use super::*;

    /// What `program` does with `args` inside the launcher's sandbox.
    async fn sandboxed(program: &Path, args: &[&str]) -> std::process::Output {
        let launcher = Launcher::new(program).unwrap();
        let output = Command::new(&launcher.script)
            .args(args)
            .output()
            .await
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("sandbox_apply"),
            "no Seatbelt profile can be applied here: {stderr}"
        );
        output
    }

    #[tokio::test]
    #[ignore = "needs macOS and Monty 1.7.0 at MONTY_BIN"]
    async fn monty_cant_read_a_file_that_it_can_read_without_the_sandbox() {
        let monty = crate::worker_tests::monty();
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("key.txt"), "topsecret").unwrap();
        let mount = format!("{}::/data::ro", folder.path().display());
        let args = ["-m", &mount, "-c", "print(open('/data/key.txt').read())"];

        let free = Command::new(&monty).args(args).output().await.unwrap();
        assert!(String::from_utf8_lossy(&free.stdout).contains("topsecret"));

        let held = sandboxed(&monty, &args).await;
        assert!(!held.status.success());
        assert!(!String::from_utf8_lossy(&held.stdout).contains("topsecret"));
    }

    /// Monty has no call that opens a socket, so `nc` stands in for a worker
    /// that was taken over.
    #[tokio::test]
    #[ignore = "needs macOS and Monty 1.7.0 at MONTY_BIN"]
    async fn a_program_in_the_sandbox_cant_open_a_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let nc = Path::new("/usr/bin/nc");
        let args = ["-v", "-z", "-w", "2", "127.0.0.1", &port];

        let free = Command::new(nc).args(args).status().await.unwrap();
        assert!(free.success());
        let held = sandboxed(nc, &args).await;
        assert!(!held.status.success());
        let stderr = String::from_utf8_lossy(&held.stderr);
        assert!(stderr.contains("Operation not permitted"), "{stderr}");
    }

    #[tokio::test]
    #[ignore = "needs macOS and Monty 1.7.0 at MONTY_BIN"]
    async fn a_program_in_the_sandbox_cant_write_a_file_or_start_another() {
        let folder = tempfile::tempdir().unwrap();
        let made = folder.path().join("made");
        let bash = Path::new("/bin/bash");
        let script = "echo started; echo x > \"$0\"; /usr/bin/true && echo ran";
        let args = ["-c", script, made.to_str().unwrap()];

        let free = Command::new(bash).args(args).output().await.unwrap();
        assert_eq!(String::from_utf8_lossy(&free.stdout), "started\nran\n");
        std::fs::remove_file(&made).unwrap();

        let held = sandboxed(bash, &args).await;
        assert_eq!(String::from_utf8_lossy(&held.stdout), "started\n");
        assert!(!made.exists());
    }

    #[tokio::test]
    #[ignore = "needs macOS and Monty 1.7.0 at MONTY_BIN"]
    async fn a_program_that_isnt_monty_is_the_wrong_version() {
        let result = crate::check(Path::new("/usr/bin/true")).await;
        assert!(
            matches!(result, Err(RunError::WrongVersion(_))),
            "{result:?}"
        );
    }
}
