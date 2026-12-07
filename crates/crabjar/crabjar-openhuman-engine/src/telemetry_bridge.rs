//! Bridge between OpenHuman turn events and CrabJar's telemetry stack.
//!
//! Phase 2 implementation. Design:
//! - Use openhuman-embed's `Completer::physical_observer` callback
//! - Map inference events to DAGR spans
//! - Feed completion data into training pipeline

use tracing::debug;

/// Placeholder for the telemetry bridge.
pub struct TelemetryBridge {
    /// Sink identifier for routing spans.
    pub sink_id: String,
}

impl TelemetryBridge {
    pub fn new(sink_id: impl Into<String>) -> Self {
        Self { sink_id: sink_id.into() }
    }

    /// Record a turn event.
    pub fn record_turn_start(&self, turn_id: &uuid::Uuid) {
        debug!(turn_id = %turn_id, sink = %self.sink_id, "Turn started");
    }

    /// Record tool call event.
    pub fn record_tool_call(
        &self,
        turn_id: &uuid::Uuid,
        tool_name: &str,
        duration_ms: u64,
    ) {
        debug!(
            turn_id = %turn_id,
            tool = tool_name,
            duration_ms = duration_ms,
            "Tool call recorded"
        );
    }

    /// Record turn completion.
    pub fn record_turn_end(
        &self,
        turn_id: &uuid::Uuid,
        tokens_used: Option<u64>,
        success: bool,
    ) {
        debug!(
            turn_id = %turn_id,
            tokens_used = ?tokens_used,
            success = success,
            "Turn completed"
        );
    }
}
