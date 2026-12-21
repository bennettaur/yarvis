//! The bridge between a factory builder's container and Yarvis.
//!
//! A container runs with no network. yarvis-server starts the container side
//! with `container exec -i` and keeps its stdin and stdout as a pipe. Inside,
//! the container side listens on loopback and sends each connection over
//! the pipe ([`mux`]). On the host, [`host`] treats every byte as hostile: it
//! lets through only the session routes a build needs, with the run
//! terminal's credentials put in place of whatever the container sent, the
//! Anthropic API with the line's credential, and `CONNECT` to the package
//! registries.

pub mod container;
pub mod frame;
pub mod gh;
#[cfg(feature = "host")]
pub mod host;
#[cfg(unix)]
pub mod image;
pub mod mux;
