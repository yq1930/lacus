mod agent;
mod assembly;
mod branch;
mod config;
mod contracts;
pub mod core;
mod error;
mod lifecycle;
mod memory;
mod memory_timeline_store;
pub mod names;
mod parts;
mod registrations;
mod scope;
mod state;
#[cfg(feature = "testing")]
pub mod testing;
mod timeline_context;
mod timeline_query;
mod timeline_store;

pub use agent::*;
pub use assembly::*;
pub use branch::*;
pub use config::*;
pub use contracts::*;
pub use core::{ContextHistory, Dispatcher, Timeline, TimelineTrace, TraceStep};
pub use error::*;
pub use lacus_agent_types::{PermissionPolicy, PermissionPreset};
pub use lifecycle::*;
pub use memory_timeline_store::*;
pub use names::Names;
pub use parts::{Feature, Generator, Mount, PartRegistry, PartScope};
pub use registrations::{Registration, Registrations};
pub use rutis::host::BoxFuture;
pub use scope::*;
pub use state::*;
pub use timeline_context::*;
pub use timeline_query::*;
pub use timeline_store::*;

/// Runs blocking work on Tokio's blocking pool, for callers that hold no
/// Tokio dependency of their own.
pub async fn spawn_blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> std::result::Result<T, tokio::task::JoinError> {
    tokio::task::spawn_blocking(work).await
}
