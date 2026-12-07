//! Bridge between CrabJar's guard layer and OpenHuman's approval gate.
//!
//! Phase 2 implementation. Design:
//! - OpenHuman's native approval gate runs first (fast path)
//! - CrabJar guard post-processes: updates trust scores, logs to DAGR
//! - For destructive ops below trust threshold, CrabJar can override

use crate::error::EngineError;

/// Placeholder for the dual-gate bridge.
pub struct GuardBridge {
    /// Scope identifier for this engine instance.
    pub scope: String,
}

impl GuardBridge {
    pub fn new(scope: impl Into<String>) -> Self {
        Self { scope: scope.into() }
    }

    /// Check if an action is approved by both gates.
    pub async fn check_action(
        &self,
        tool_name: &str,
        _arguments: &serde_json::Value,
        openhuman_approved: bool,
    ) -> Result<(), EngineError> {
        if !openhuman_approved {
            return Err(EngineError::GuardRejected {
                reason: format!("OpenHuman approval gate rejected: {tool_name}"),
                trust_level: 0,
                required: 1,
            });
        }
        // Phase 2: CrabJar guard post-check here
        Ok(())
    }
}
