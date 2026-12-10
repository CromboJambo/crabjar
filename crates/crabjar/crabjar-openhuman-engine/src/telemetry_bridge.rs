//! Bridge between OpenHuman turn events and CrabJar's telemetry stack.
//!
//! Maps OpenHuman execution events to structured log events that DAGR
//! can consume for observability:
//! - Turn start/end → lifecycle events with duration metrics
//! - Tool calls → tool execution events
//! - Token usage → cost tracking attributes

use std::sync::{Arc, Mutex};
use std::collections::HashMap;

use tracing::{debug, info, instrument, warn};
use uuid::Uuid;

/// Telemetry bridge that records OpenHuman execution events as structured logs.
///
/// Uses CrabJar's existing tracing infrastructure to emit events in a format
/// consumable by DAGR for visualization and analysis.
#[derive(Debug)]
pub struct TelemetryBridge {
    /// Sink identifier for routing events.
    pub sink_id: String,
    
    /// Active turns tracking (for duration calculation).
    active_turns: Arc<Mutex<HashMap<Uuid, std::time::Instant>>>,
}

impl TelemetryBridge {
    pub fn new(sink_id: impl Into<String>) -> Self {
        Self {
            sink_id: sink_id.into(),
            active_turns: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Record a turn start event.
    #[instrument(skip_all)]
    pub fn record_turn_start(&self, turn_id: &Uuid, thread_id: Option<&str>) {
        info!(
            sink_id = %self.sink_id,
            turn_id = %turn_id,
            thread_id = thread_id.unwrap_or("none"),
            event = "openhuman.turn.start",
            "Turn started"
        );
        
        let mut turns = self.active_turns.lock().unwrap();
        turns.insert(*turn_id, std::time::Instant::now());
    }

    /// Record a tool call event.
    #[instrument(skip_all)]
    pub fn record_tool_call(
        &self,
        turn_id: &Uuid,
        tool_name: &str,
        duration_ms: u64,
        success: bool,
    ) {
        info!(
            sink_id = %self.sink_id,
            turn_id = %turn_id,
            event = "openhuman.tool_call",
            tool_name = %tool_name,
            duration_ms = duration_ms,
            success = success,
            "Tool call completed"
        );
    }

    /// Record turn completion and calculate duration.
    #[instrument(skip_all)]
    pub fn record_turn_end(
        &self,
        turn_id: &Uuid,
        tokens_used: Option<u64>,
        success: bool,
        duration_ms: u64,
    ) {
        let mut turns = self.active_turns.lock().unwrap();
        turns.remove(turn_id);
        
        info!(
            sink_id = %self.sink_id,
            turn_id = %turn_id,
            event = "openhuman.turn.end",
            tokens_used = ?tokens_used,
            success = success,
            duration_ms = duration_ms,
            "Turn completed"
        );
    }

    /// Record an error event.
    #[instrument(skip_all)]
    pub fn record_error(&self, turn_id: &Uuid, error: &str) {
        warn!(
            sink_id = %self.sink_id,
            turn_id = %turn_id,
            event = "openhuman.turn.error",
            error = %error,
            "Turn failed"
        );
    }
}

impl Default for TelemetryBridge {
    fn default() -> Self {
        Self::new("default")
    }
}
