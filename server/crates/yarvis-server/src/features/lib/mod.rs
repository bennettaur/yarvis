//! Small shared helpers: keyed locks and run registries. Ported from
//! `sidecar/src/lib/`.

pub mod keyed_lock;
pub mod run_registry;

pub use keyed_lock::{KeyedLock, KeyedLockGuard};
pub use run_registry::{RunAlreadyActive, RunRegistry, RunRegistryOptions};
