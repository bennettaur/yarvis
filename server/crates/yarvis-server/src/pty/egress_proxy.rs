//! The HTTP proxy a locked factory builder's commands reach the network
//! through, named in its sandbox settings as `httpProxyPort`. It is the
//! container bridge's egress proxy (`yarvis_bridge::host::serve_egress`) on
//! a loopback port: a `CONNECT` only to the package registries, the TLS
//! server name held to the host asked for, public addresses only, and npm's
//! registry answered read-only, so `npm publish` has nowhere to go.
//!
//! Each builder session gets its own, closed with every connection through
//! it when the session's shell exits. Any local process can connect to the port, which gives it no more
//! than it already has: the public registries.

use std::sync::Arc;

use yarvis_bridge::host::{EgressPolicy, serve_egress};

const ACCEPT_RETRY: std::time::Duration = std::time::Duration::from_millis(100);

/// Connections open at once. An install opens a few dozen at most, and each
/// read-only one holds TLS state and a client of its own in the server.
const MAX_CONNECTIONS: usize = 64;

/// A listening proxy. Dropping it stops serving and ends the connections it
/// had open.
pub struct EgressProxy {
    port: u16,
    task: tokio::task::JoinHandle<()>,
}

impl EgressProxy {
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for EgressProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Opens a proxy on a free loopback port that reaches only `hosts`. Needs
/// a Tokio runtime to serve on.
pub fn open(hosts: &[&str]) -> Result<EgressProxy, String> {
    let runtime = tokio::runtime::Handle::try_current()
        .map_err(|_| "no async runtime to serve the builder's proxy on")?;
    // Made now, so a certificate that can't be made fails the start rather
    // than every install.
    yarvis_bridge::host::RegistryCa::shared()?;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.set_nonblocking(true).map(|()| listener))
        .map_err(|e| format!("couldn't open the builder's proxy: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let listener = tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string())?;
    let policy = Arc::new(EgressPolicy::hosts(hosts));
    let task = runtime.spawn(async move {
        // Held by this task, so aborting it aborts every connection too.
        let mut connections = tokio::task::JoinSet::new();
        loop {
            while connections.try_join_next().is_some() {}
            let stream = match listener.accept().await {
                Ok((stream, _)) => stream,
                Err(e) => {
                    // Out of file descriptors, say: retrying at once would spin.
                    tracing::warn!("[factory] a builder's proxy couldn't accept: {e}");
                    tokio::time::sleep(ACCEPT_RETRY).await;
                    continue;
                }
            };
            if connections.len() >= MAX_CONNECTIONS {
                continue;
            }
            let _ = stream.set_nodelay(true);
            let policy = policy.clone();
            connections.spawn(async move { serve_egress(stream, &policy).await });
        }
    });
    Ok(EgressProxy { port, task })
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[tokio::test]
    async fn the_proxy_reaches_only_its_hosts_and_closes_when_dropped() {
        let proxy = open(&["static.crates.io"]).unwrap();
        let port = proxy.port();
        let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        socket
            .write_all(b"CONNECT github.com:443 HTTP/1.1\r\nHost: github.com:443\r\n\r\n")
            .await
            .unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
        assert!(answer.contains("static.crates.io"), "{answer}");

        drop(proxy);
        until_refused(port).await;
    }

    /// Waits for the port to refuse connections, which it does once the
    /// accept loop's task has been aborted and the listener dropped.
    async fn until_refused(port: u16) {
        for _ in 0..200 {
            if tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_err()
            {
                return;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the proxy still listens after being dropped");
    }
}
