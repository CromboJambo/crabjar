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
}

/// Convenience result alias for this crate.
pub type Result<T> = std::result::Result<T, PickerError>;
