//! The container side: three loopback listeners whose connections go over
//! the pipe as they are. It holds no credential and decides nothing; the
//! host side checks everything that arrives.

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;

use crate::frame::{Channel, FrameError};
use crate::mux::{Mux, Role};

/// The ports the container side listens on, inside the container's own
/// network namespace.
#[derive(Debug, Clone, Copy)]
pub struct Ports {
    /// Stands in for the session listener (`YARVIS_SIDECAR_PORT`).
    pub session: u16,
    /// `ANTHROPIC_BASE_URL`.
    pub model: u16,
    /// `HTTPS_PROXY`.
    pub proxy: u16,
}

const ACCEPT_RETRY: std::time::Duration = std::time::Duration::from_millis(100);

/// Large enough that a bulk transfer fills each frame.
pub const COPY_BUFFER: usize = 64 * 1024;

pub const PORTS: Ports = Ports {
    session: 7480,
    model: 7481,
    proxy: 7482,
};

/// Node reads extra trusted CAs from the file this names, and so do npm,
/// Bun, pnpm and yarn, which run on it or honour it. It is how a builder
/// trusts the proxy's read-only npm registry.
pub const REGISTRY_CA_ENV: &str = "NODE_EXTRA_CA_CERTS";

/// Where the host writes the registry CA in a builder's container, before
/// each session.
pub const REGISTRY_CA_PATH: &str = "/home/builder/.yarvis/registry-ca.pem";

/// Put in place of each token the container's hooks and `.mcp.json` send.
/// The host side drops what the container sends and adds the real ones.
pub const PLACEHOLDER_TOKEN: &str = "held-by-yarvis";

/// The environment a builder session in the container runs with: the
/// session listener, the model API and the package registries all reached
/// through the bridge's listeners. The session key isn't secret and the
/// attention hook's body names it, so it is the real one; the host side
/// refuses a body that names another.
pub fn session_env(session_key: &str, workspace_id: &str) -> Vec<(String, String)> {
    let proxy = format!("http://127.0.0.1:{}", PORTS.proxy);
    [
        ("YARVIS_SIDECAR_PORT", PORTS.session.to_string()),
        ("YARVIS_ATTENTION_TOKEN", PLACEHOLDER_TOKEN.to_string()),
        ("YARVIS_SESSION_KEY", session_key.to_string()),
        ("YARVIS_SESSION_TOKEN", PLACEHOLDER_TOKEN.to_string()),
        ("YARVIS_MCP_TOKEN", PLACEHOLDER_TOKEN.to_string()),
        ("YARVIS_WORKSPACE_ID", workspace_id.to_string()),
        (
            "ANTHROPIC_BASE_URL",
            format!("http://127.0.0.1:{}", PORTS.model),
        ),
        ("ANTHROPIC_API_KEY", PLACEHOLDER_TOKEN.to_string()),
        (REGISTRY_CA_ENV, REGISTRY_CA_PATH.to_string()),
        ("HTTPS_PROXY", proxy.clone()),
        ("https_proxy", proxy),
        ("NO_PROXY", "127.0.0.1,localhost".to_string()),
        ("no_proxy", "127.0.0.1,localhost".to_string()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect()
}

/// Binds the listeners. Done before the bridge says hello, so the host
/// knows they are up once it hears it.
pub async fn bind(ports: Ports) -> std::io::Result<Vec<(Channel, TcpListener)>> {
    Ok(vec![
        (
            Channel::Session,
            TcpListener::bind(("127.0.0.1", ports.session)).await?,
        ),
        (
            Channel::Model,
            TcpListener::bind(("127.0.0.1", ports.model)).await?,
        ),
        (
            Channel::Egress,
            TcpListener::bind(("127.0.0.1", ports.proxy)).await?,
        ),
    ])
}

/// Serves until the pipe closes.
pub async fn serve<R, W>(
    reader: R,
    writer: W,
    listeners: Vec<(Channel, TcpListener)>,
) -> Result<(), FrameError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mux = Mux::start(reader, writer, Role::Container);
    let mut accepting = Vec::new();
    for (channel, listener) in listeners {
        let opener = mux.opener.clone();
        accepting.push(tokio::spawn(async move {
            loop {
                let mut socket = match listener.accept().await {
                    Ok((socket, _)) => socket,
                    // Out of file descriptors, say: retrying at once would
                    // spin.
                    Err(e) => {
                        eprintln!("yarvis bridge: couldn't accept a connection: {e}");
                        tokio::time::sleep(ACCEPT_RETRY).await;
                        continue;
                    }
                };
                let opener = opener.clone();
                tokio::spawn(async move {
                    let Ok(mut stream) = opener.open(channel).await else {
                        return;
                    };
                    let _ = socket.set_nodelay(true);
                    let _ = tokio::io::copy_bidirectional_with_sizes(
                        &mut socket,
                        &mut stream,
                        COPY_BUFFER,
                        COPY_BUFFER,
                    )
                    .await;
                });
            }
        }));
    }
    let result = mux
        .done
        .await
        .unwrap_or_else(|e| Err(FrameError::Invalid(format!("the bridge stopped: {e}"))));
    for task in accepting {
        task.abort();
    }
    result
}
