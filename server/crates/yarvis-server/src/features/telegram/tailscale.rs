//! Publishing the server on the user's tailnet for `/tailscale`, through the
//! Tailscale CLI: connects the machine if it is disconnected, then points
//! `tailscale serve` at the server's port. Only ever `serve`, never `funnel`,
//! which would publish to the whole internet.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;

/// Absolute paths, because a server started by launchd or from Finder has
/// neither Homebrew nor the app on its `PATH`. The app comes first: a Homebrew
/// CLI beside it would look for a daemon of its own.
const CLI_CANDIDATES: &[&str] = &[
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    "/opt/homebrew/bin/tailscale",
    "/usr/local/bin/tailscale",
    "/usr/bin/tailscale",
];

/// For the whole attempt. `up` waits for a sign-in and `serve` for HTTPS to be
/// turned on, both forever, and the bot handles no other message meanwhile.
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(45);
/// Keeps an error inside one chat message.
const MAX_ERROR_CHARS: usize = 500;

#[derive(Clone)]
pub struct Tailscale {
    candidates: Vec<PathBuf>,
}

impl Default for Tailscale {
    fn default() -> Self {
        Self::with_candidates(CLI_CANDIDATES.iter().map(PathBuf::from).collect())
    }
}

impl Tailscale {
    pub fn with_candidates(candidates: Vec<PathBuf>) -> Self {
        Self { candidates }
    }

    /// Connects to the tailnet and publishes the server listening on `bind`
    /// over HTTPS. Returns the machine's tailnet host name. An error is a
    /// message for the user.
    pub async fn publish(&self, bind: SocketAddr) -> Result<String, String> {
        // `tailscale serve <port>` always forwards to 127.0.0.1.
        if bind.ip() != Ipv4Addr::LOCALHOST && !bind.ip().is_unspecified() {
            return Err(format!(
                "Yarvis listens on {bind}, which `tailscale serve` can't reach. Set bind to 127.0.0.1 in server.toml."
            ));
        }
        let cli = self
            .candidates
            .iter()
            .find(|path| path.is_file())
            .ok_or("Tailscale isn't installed on the server's machine.")?;
        tokio::time::timeout(PUBLISH_TIMEOUT, connect_and_serve(cli, bind.port()))
            .await
            .map_err(|_| {
                format!(
                    "Tailscale didn't finish in {}s. Check that it is signed in, and that MagicDNS and HTTPS Certificates are on in its admin console.",
                    PUBLISH_TIMEOUT.as_secs()
                )
            })?
    }
}

async fn connect_and_serve(cli: &Path, port: u16) -> Result<String, String> {
    // Before `up`: saved Funnel settings go live again on connecting.
    let serving = run_json(cli, &["serve", "status", "--json"]).await?;
    check_not_public(&serving)?;

    let mut status = run_json(cli, &["status", "--json"]).await?;
    match status["BackendState"].as_str() {
        Some("Running") => {}
        Some("NeedsLogin" | "NeedsMachineAuth") => {
            return Err(
                "Tailscale needs you to sign in or approve the machine first. Do that on the server's machine."
                    .into(),
            );
        }
        _ => {
            // No flags, so it reconnects with the settings it already has.
            run(cli, &["up"]).await?;
            status = run_json(cli, &["status", "--json"]).await?;
        }
    }
    let host = status["Self"]["DNSName"]
        .as_str()
        .map(|name| name.trim_end_matches('.'))
        .filter(|name| !name.is_empty())
        .ok_or("Tailscale gave this machine no DNS name. Turn on MagicDNS in the Tailscale admin console.")?
        .to_string();

    check_free(&serving, &host, port)?;
    run(cli, &["serve", "--bg", &port.to_string()]).await?;
    Ok(host)
}

fn check_not_public(serving: &Value) -> Result<(), String> {
    let public = serving["AllowFunnel"]
        .as_object()
        .and_then(|ports| ports.iter().find(|(_, on)| **on == true));
    match public {
        Some((address, _)) => Err(format!(
            "Tailscale Funnel opens {address} to the whole internet. Turn Funnel off on the server's machine first."
        )),
        None => Ok(()),
    }
}

/// Refuses when the machine's HTTPS address already serves something else,
/// since `tailscale serve` would replace it without asking.
fn check_free(serving: &Value, host: &str, port: u16) -> Result<(), String> {
    let port_443 = &serving["TCP"]["443"];
    let root = &serving["Web"][format!("{host}:443")]["Handlers"]["/"];
    let ours = [
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
    ];
    let forwards_tcp = !port_443.is_null() && port_443["HTTPS"] != true;
    let serves_yarvis = root["Proxy"]
        .as_str()
        .is_some_and(|proxy| ours.iter().any(|o| o == proxy.trim_end_matches('/')));
    if forwards_tcp || (!root.is_null() && !serves_yarvis) {
        let target = root["Proxy"].as_str().unwrap_or("something else");
        return Err(format!(
            "https://{host} already serves {target}, not Yarvis on port {port}. Remove it with `tailscale serve --https=443 off` on the server's machine first."
        ));
    }
    Ok(())
}

async fn run_json(cli: &Path, args: &[&str]) -> Result<Value, String> {
    let out = run(cli, args).await?;
    serde_json::from_str(&out)
        .map_err(|e| format!("couldn't read `tailscale {}`: {e}", args.join(" ")))
}

async fn run(cli: &Path, args: &[&str]) -> Result<String, String> {
    let name = format!("tailscale {}", args.join(" "));
    let output = tokio::process::Command::new(cli)
        .args(args)
        // The Mac app's binary is both the app and the CLI.
        .env("TAILSCALE_BE_CLI", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("couldn't run `{name}`: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail: String = stderr.trim().chars().take(MAX_ERROR_CHARS).collect();
        return Err(format!("`{name}` failed: {detail}"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HOST: &str = "mac.tail1.ts.net";

    fn serving(proxy: &str) -> Value {
        json!({
            "TCP": { "443": { "HTTPS": true } },
            "Web": { "mac.tail1.ts.net:443": { "Handlers": { "/": { "Proxy": proxy } } } },
        })
    }

    #[test]
    fn publishes_when_nothing_is_served_or_yarvis_already_is() {
        assert_eq!(check_free(&json!({}), HOST, 7878), Ok(()));
        assert_eq!(
            check_free(&serving("http://127.0.0.1:7878"), HOST, 7878),
            Ok(())
        );
    }

    #[test]
    fn refuses_to_replace_something_else() {
        let err = check_free(&serving("http://127.0.0.1:3000"), HOST, 7878).unwrap_err();
        assert!(
            err.contains("already serves http://127.0.0.1:3000"),
            "{err}"
        );
        let files = json!({
            "TCP": { "443": { "HTTPS": true } },
            "Web": { "mac.tail1.ts.net:443": { "Handlers": { "/": { "Path": "/srv" } } } },
        });
        assert!(check_free(&files, HOST, 7878).is_err());
        let tcp = json!({ "TCP": { "443": { "TCPForward": "127.0.0.1:22" } } });
        assert!(check_free(&tcp, HOST, 7878).is_err());
    }

    #[test]
    fn refuses_while_funnel_makes_any_port_public() {
        let funnel = |on: bool| json!({ "AllowFunnel": { "mac.tail1.ts.net:8443": on } });
        let err = check_not_public(&funnel(true)).unwrap_err();
        assert!(err.contains("Funnel"), "{err}");
        assert_eq!(check_not_public(&funnel(false)), Ok(()));
        assert_eq!(check_not_public(&json!({})), Ok(()));
    }

    #[tokio::test]
    async fn refuses_a_bind_address_serve_cant_reach() {
        let tailscale = Tailscale::with_candidates(Vec::new());
        for bind in ["192.168.1.20:7878", "[::1]:7878"] {
            let err = tailscale.publish(bind.parse().unwrap()).await.unwrap_err();
            assert!(err.contains("can't reach"), "{bind}: {err}");
        }
        let err = tailscale
            .publish("127.0.0.1:7878".parse().unwrap())
            .await
            .unwrap_err();
        assert!(err.contains("isn't installed"), "{err}");
    }
}
