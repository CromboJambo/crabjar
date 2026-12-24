//! Config sync: mirror declarative config from agent homes
//! (`~/.hermes`, `~/.unsloth`) into `~/.crabjar/config/<home>/`.
//!
//! Phase 1 of making `.crabjar` the source of truth: one-way import with
//! drift detection. Secret-bearing files are hard-denied (never copied).
//! The `mode = "canonical"` field is reserved for phase 2 (writeback /
//! symlink flip) and is rejected until implemented.

pub mod engine;
pub mod fleet;
pub mod manifest;
pub mod mirror;
pub mod scan;
pub mod state;
pub mod types;

pub use engine::Engine;
pub use manifest::{
    Manifest, SyncSource, default_manifest, load_manifest, manifest_path, state_path,
};
pub use types::{FleetReport, MachineFleetStatus, StatusReport, SyncReport};
