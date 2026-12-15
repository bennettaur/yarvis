//! Every program the container runtime support starts goes through
//! [`ContainerRunner`], so tests can answer for a `container` CLI that isn't
//! installed. Arguments are always argv: nothing here builds a shell string.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

/// The programs the runtime support may start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Program {
    /// Apple's `container` CLI.
    Container,
    /// `sw_vers`, for the macOS version.
    SwVers,
    /// `uname`, for the CPU architecture.
    Uname,
    /// Claude Code, for its version. The program comes from the `agentCommand`
    /// setting, as for the app's other Claude Code runs.
    Claude(String),
}

impl Program {
    fn executable(&self) -> &str {
        match self {
            Self::Container => "container",
            Self::SwVers => "sw_vers",
            Self::Uname => "uname",
            Self::Claude(program) => program,
        }
    }
}

/// One invocation.
#[derive(Debug, Clone)]
pub struct Invocation {
    pub program: Program,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub timeout: Duration,
}

/// What a finished program printed. `success` is false for a non-zero exit.
#[derive(Debug, Clone, Default)]
pub struct Output {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

pub type RunFuture<'a> = Pin<Box<dyn Future<Output = Result<Output, String>> + Send + 'a>>;

/// Starts a program and waits for it. `Err` means it couldn't run or timed
/// out; a program that ran and failed is `Ok` with `success` false.
pub trait ContainerRunner: Send + Sync {
    fn run(&self, invocation: Invocation) -> RunFuture<'_>;
}

/// Runs the real programs.
pub struct SystemRunner;

impl ContainerRunner for SystemRunner {
    fn run(&self, invocation: Invocation) -> RunFuture<'_> {
        Box::pin(async move {
            let name = invocation.program.executable().to_string();
            let mut command = Command::new(&name);
            command
                .args(&invocation.args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            if let Some(cwd) = &invocation.cwd {
                command.current_dir(cwd);
            }
            let out = tokio::time::timeout(invocation.timeout, command.output())
                .await
                .map_err(|_| format!("`{name}` didn't finish in time"))?
                .map_err(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => format!("`{name}` isn't installed"),
                    _ => format!("couldn't run `{name}`: {e}"),
                })?;
            Ok(Output {
                success: out.status.success(),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            })
        })
    }
}
