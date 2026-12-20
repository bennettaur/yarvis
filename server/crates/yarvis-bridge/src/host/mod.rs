//! The host side of the bridge: what each stream the container opens may
//! reach, and with which credentials.

mod egress;
mod http;
mod inspect;
mod read_only;
mod sni;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::oneshot;
use tokio::task::{AbortHandle, JoinHandle};

pub use egress::{
    EgressPolicy, PublicDns, REGISTRY_HOSTS, Resolve, ResolveFuture, serve as serve_egress,
};
pub use http::{ALLOWED_BETAS, ModelCredential, ModelUpstream, SessionUpstream};
pub use read_only::{READ_ONLY_HOST, RegistryCa};

/// Whether the bridge would pass this Messages API body on a line with a
/// credential.
pub fn check_model_request(body: &[u8]) -> Result<(), String> {
    inspect::check(body, &|_| {})
}

use crate::frame::{Channel, FrameError};
use crate::mux::{Mux, Role};

struct AbortOnDrop([AbortHandle; 2]);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

pub struct HostConfig {
    pub session: SessionUpstream,
    pub model: ModelUpstream,
    pub egress: EgressPolicy,
}

pub struct Running {
    /// Fires once the container side is listening.
    pub ready: oneshot::Receiver<()>,
    /// Ends when the pipe closes, or with the error that ended it.
    pub done: JoinHandle<Result<(), FrameError>>,
}

/// Serves the container's streams until the pipe closes. `reader` is the
/// container side's stdout and `writer` its stdin.
pub fn start<R, W>(reader: R, writer: W, config: HostConfig) -> Result<Running, String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    http::check_config(&config)?;
    let clients = http::Clients::new()?;
    let config = Arc::new(config);
    let Mux {
        mut incoming,
        ready,
        done,
        ..
    } = Mux::start(reader, writer, Role::Host);
    let accepting = tokio::spawn(async move {
        while let Some(stream) = incoming.recv().await {
            let config = config.clone();
            let clients = clients.clone();
            match stream.channel {
                Channel::Session | Channel::Model => {
                    tokio::spawn(http::serve(stream.stream, stream.channel, config, clients));
                }
                Channel::Egress => {
                    tokio::spawn(async move { egress::serve(stream.stream, &config.egress).await });
                }
            }
        }
    });
    // Aborting this task stops the mux and the accept loop with it.
    let stop = AbortOnDrop([done.abort_handle(), accepting.abort_handle()]);
    let done = tokio::spawn(async move {
        let _stop = stop;
        done.await
            .unwrap_or_else(|e| Err(FrameError::Invalid(format!("the bridge stopped: {e}"))))
    });
    Ok(Running { ready, done })
}
