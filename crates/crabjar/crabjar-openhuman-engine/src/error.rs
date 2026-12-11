//! Error types for the OpenHuman engine integration.

use thiserror::Error;

/// Errors from the OpenHuman execution engine.
#[derive(Error, Debug)]
pub enum EngineError {
    #[error("OpenHuman runtime error: {0}")]
    Runtime(String),

    #[error(
        "Guard layer rejected action: {reason} (trust_level={trust_level}, required={required})"
    )]
    GuardRejected {
        reason: String,
        trust_level: u8,
        required: u8,
    },

    #[error("Telemetry sink error: {0}")]
    Telemetry(String),

    #[error("Configuration error: {0}")]
    Config(String),

    #[error("Turn timed out after {max_steps}s")]
    MaxStepsExceeded { max_steps: u64 },

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}
