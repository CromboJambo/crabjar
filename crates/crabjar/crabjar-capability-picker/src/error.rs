//! Error types for the capability picker.

use thiserror::Error;

/// Errors produced by capability projection, activation, and selection.
#[derive(Debug, Error)]
pub enum PickerError {
    /// Backing tool registry failed.
    #[error("tool registry error: {0}")]
    Registry(#[from] crabjar_tool_registry::ToolRegistryError),

    /// SQLite operation failed.
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// A capability id was not present in the catalog.
    #[error("capability not found: {0}")]
    CapabilityNotFound(String),

    /// Filesystem read failed.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// A selection strategy failed or produced an invalid result.
    #[error("selection strategy error: {0}")]
    Strategy(String),

    /// The decision client (escalation brain) failed.
    #[error("decision client error: {0}")]
    Decision(String),

    /// The capability is part of the always-on core and cannot be deactivated.
    #[error("capability is always-on core: {0}")]
    CoreCapability(String),

    /// Rule-set config or policy file error (line-numbered where applicable).
    #[error("config error: {0}")]
    Config(String),

    /// Usage telemetry serialization or capture failure.
    #[error("usage telemetry error: {0}")]
    Usage(String),
}

/// Convenience result alias for this crate.
pub type Result<T> = std::result::Result<T, PickerError>;
