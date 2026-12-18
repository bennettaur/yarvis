//! Whether this Mac can run container builders: Apple silicon, macOS 26 or
//! later, the `container` CLI, its system service running, and Rosetta when
//! `container` is set to build with it. Yarvis only
//! reports what's missing. It never installs `container` or starts its
//! service, which the user does once from a terminal.

use std::time::Duration;

use regex::Regex;
use serde::Serialize;

use super::runner::{ContainerRunner, Invocation, Program};

/// Container lines need macOS 26: on 15, `container` has no container
/// networks and its default networking is fragile.
pub const MIN_MACOS_MAJOR: u32 = 26;

const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Where macOS installs Rosetta.
pub const ROSETTA_DIR: &str = "/Library/Apple/usr/share/rosetta";

pub const ROSETTA_PROBLEM: &str = "`container` is set to build with Rosetta, which isn't installed. \
    Install it with `softwareupdate --install-rosetta`, or set `rosetta = false` under \
    `[build]` in ~/.config/container/config.toml and run `container system stop` then \
    `container system start`.";

/// What Settings shows about the runtime. `problems` is empty when container
/// builders can run here.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    pub architecture: Option<String>,
    pub macos_version: Option<String>,
    pub container_version: Option<String>,
    pub system_running: bool,
    /// The host's Claude Code version, which the base image pins. `None`
    /// when it isn't installed or printed something other than a plain
    /// version.
    pub claude_version: Option<String>,
    pub problems: Vec<String>,
}

impl RuntimeStatus {
    pub fn ready(&self) -> bool {
        self.problems.is_empty()
    }
}

async fn probe(runner: &dyn ContainerRunner, program: Program, args: &[&str]) -> Option<String> {
    let out = runner
        .run(Invocation {
            program,
            args: args.iter().map(|a| a.to_string()).collect(),
            cwd: None,
            timeout: PROBE_TIMEOUT,
        })
        .await
        .ok()?;
    out.success.then_some(out.stdout)
}

/// Checks every requirement, each with its own short-lived program.
/// `rosetta_installed` says whether Rosetta is on this Mac.
pub async fn detect(
    runner: &dyn ContainerRunner,
    claude_program: String,
    rosetta_installed: bool,
) -> RuntimeStatus {
    let (arch, macos, container, claude) = tokio::join!(
        probe(runner, Program::Uname, &["-m"]),
        probe(runner, Program::SwVers, &["-productVersion"]),
        probe(runner, Program::Container, &["--version"]),
        probe(runner, Program::Claude(claude_program), &["--version"]),
    );
    let architecture = arch.map(|a| a.trim().to_string()).filter(|a| !a.is_empty());
    let macos_version = macos
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let container_version = container.as_deref().and_then(parse_container_version);
    // The service is only worth asking about once the CLI answered.
    let system_running = container_version.is_some()
        && runner
            .run(Invocation {
                program: Program::Container,
                args: vec!["system".into(), "status".into()],
                cwd: None,
                timeout: PROBE_TIMEOUT,
            })
            .await
            .is_ok_and(|out| out.success);
    let claude_version = claude.as_deref().and_then(parse_claude_version);
    // The builder VM won't start when `container` wants Rosetta and it's missing.
    let needs_rosetta = system_running
        && !rosetta_installed
        && probe(runner, Program::Container, &["system", "property", "list"])
            .await
            .is_some_and(|out| builds_with_rosetta(&out));

    let mut problems = Vec::new();
    if architecture.as_deref() != Some("arm64") {
        problems.push("Container builders need a Mac with Apple silicon.".to_string());
    }
    if !macos_version.as_deref().is_some_and(macos_supported) {
        problems.push(format!(
            "Container builders need macOS {MIN_MACOS_MAJOR} or later."
        ));
    }
    if container_version.is_none() {
        problems.push(
            "Apple's `container` CLI isn't installed, or didn't report a version. Install it from github.com/apple/container."
                .to_string(),
        );
    } else if !system_running {
        problems.push(
            "The `container` system service isn't running. Start it with `container system start`."
                .to_string(),
        );
    }
    if needs_rosetta {
        problems.push(ROSETTA_PROBLEM.to_string());
    }
    if claude_version.is_none() {
        problems.push(
            "Claude Code didn't report a plain version (such as 2.1.3), so the base image can't pin it."
                .to_string(),
        );
    }
    RuntimeStatus {
        architecture,
        macos_version,
        container_version,
        system_running,
        claude_version,
        problems,
    }
}

/// Whether `container system property list`, which prints TOML, has
/// `rosetta = true` under `[build]`. Output it can't read counts as no.
fn builds_with_rosetta(properties: &str) -> bool {
    properties
        .parse::<toml::Table>()
        .ok()
        .and_then(|table| table.get("build")?.get("rosetta")?.as_bool())
        .unwrap_or(false)
}

fn macos_supported(version: &str) -> bool {
    version
        .split('.')
        .next()
        .and_then(|major| major.parse::<u32>().ok())
        .is_some_and(|major| major >= MIN_MACOS_MAJOR)
}

/// The first version number in `container --version`'s output.
fn parse_container_version(out: &str) -> Option<String> {
    let re = Regex::new(r"\b(\d+\.\d+\.\d+)\b").expect("static regex");
    re.captures(out).map(|c| c[1].to_string())
}

/// Claude Code prints `2.1.3 (Claude Code)`. Only a plain `x.y.z` is taken,
/// since it becomes a build argument the image installs by.
pub fn parse_claude_version(out: &str) -> Option<String> {
    let first = out.split_whitespace().next()?;
    is_plain_semver(first).then(|| first.to_string())
}

pub fn is_plain_semver(text: &str) -> bool {
    let re = Regex::new(r"^(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})$")
        .expect("static regex");
    re.is_match(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    // `container system property list` from container 1.7.1, trimmed.
    const PROPERTIES: &str = "[build]\ncpus = 2\nimage = \"ghcr.io/apple/container-builder-shim/builder:0.13.3\"\nmemory = \"2048mb\"\nrosetta = ROSETTA\n\n[container]\ncpus = 4\n\n[machine]\nhomeMount = \"rw\"\n";

    #[test]
    fn rosetta_is_read_from_the_build_properties() {
        assert!(builds_with_rosetta(&PROPERTIES.replace("ROSETTA", "true")));
        assert!(!builds_with_rosetta(
            &PROPERTIES.replace("ROSETTA", "false")
        ));
        assert!(!builds_with_rosetta("[container]\nrosetta = true\n"));
        assert!(!builds_with_rosetta("not toml ["));
    }

    #[test]
    fn only_a_plain_claude_version_is_taken() {
        assert_eq!(
            parse_claude_version("2.1.3 (Claude Code)\n").as_deref(),
            Some("2.1.3")
        );
        for bad in [
            "",
            "2.1",
            "v2.1.3",
            "2.1.3-beta",
            "2.1.3;rm",
            "02.1.3",
            "2.1.3.4",
            "$(id)",
        ] {
            assert_eq!(parse_claude_version(bad), None, "{bad}");
        }
    }

    #[test]
    fn macos_26_and_later_are_supported() {
        assert!(macos_supported("26.0"));
        assert!(macos_supported("27.1.2"));
        assert!(!macos_supported("15.6"));
        assert!(!macos_supported("x"));
    }

    #[test]
    fn the_container_version_is_read_from_its_banner() {
        assert_eq!(
            parse_container_version("container CLI version 1.7.1 (build: release)").as_deref(),
            Some("1.7.1")
        );
        assert_eq!(parse_container_version("no version here"), None);
    }
}
