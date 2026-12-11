//! CrabJar OpenHuman Engine
//!
//! Wraps OpenHuman execution with CrabJar's safety (guard layer) and
//! observability (telemetry) to use OpenHuman as the execution engine
//! behind CrabJar's trust/annealing system.
//!
//! # Phase 1: Subprocess Mode
//!
//! Runs `openhuman-cli` as a managed subprocess. Avoids native library
//! conflicts and provides process isolation.
//!
//! # Phase 2: Direct Linking (planned)
//!
//! Once rusqlite versions align, switch to `openhuman-embed` for
//! in-process guard interception and telemetry callbacks.
//!
//! # License
//!
//! OpenHuman is GPL-3.0. CrabJar is AGPL-3.0. Subprocess mode keeps
//! the license boundary clean (no linking). Direct linking in Phase 2
//! produces an AGPL-3.0 combined work.

pub mod adapter;
pub mod config;
pub mod config_gen;
pub mod engine;
pub mod error;
pub mod guard_bridge;
pub mod telemetry_bridge;

pub use adapter::{OpenHumanWorkItemRunner, WorkItemResult, WorkItemStatus};
pub use config::{EngineConfig, ProviderConfig};
pub use engine::{
    AgentEngine, EngineMetadata, OpenHumanEngine, ToolCallRecord, TurnInput, TurnOutput,
};
pub use error::EngineError;

#[cfg(test)]
mod tests;
