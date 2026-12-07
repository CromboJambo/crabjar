//! Adapter between OpenHuman execution and CrabJar's WorkItem pipeline.
//!
//! This module provides `OpenHumanWorkItemRunner` which takes a CrabJar
//! `WorkItem` (objective + plan) and delegates execution to OpenHuman,
//! then maps the results back into CrabJar's status/observation model.
//!
//! # Design
//!
//! ```text
//! CrabJar WorkItem ──► OpenHumanWorkItemRunner ──► openhuman-cli
//!        │                        │                      │
//!        │◄── Status/Observations ◄──────────────────────┘
//!        │
//!   Guard Layer (trust/annealing)
//!   Telemetry (DAGR spans)
//! ```

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tracing::{info, instrument};
use uuid::Uuid;

use crate::config::EngineConfig;
use crate::engine::{AgentEngine, OpenHumanEngine, TurnInput};
use crate::error::EngineError;

/// Result of running a WorkItem through the OpenHuman engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkItemResult {
    /// The work item ID this result corresponds to.
    pub work_item_id: Uuid,

    /// Final status after execution.
    pub status: WorkItemStatus,

    /// The agent's final response/summary.
    pub summary: String,

    /// Tool calls made during execution.
    pub tool_calls: Vec<crate::engine::ToolCallRecord>,

    /// Total tokens used across all turns.
    pub total_tokens: u64,

    /// Total duration in milliseconds.
    pub total_duration_ms: u64,

    /// Number of turns executed.
    pub turns_executed: u32,
}

/// Status of a WorkItem after OpenHuman execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkItemStatus {
    Completed,
    PartiallyCompleted,
    Failed,
    TimedOut,
    Blocked,
}

impl std::fmt::Display for WorkItemStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

/// Runs CrabJar WorkItems through the OpenHuman execution engine.
pub struct OpenHumanWorkItemRunner {
    engine: Arc<OpenHumanEngine>,
    config: EngineConfig,
}

impl OpenHumanWorkItemRunner {
    /// Create a new runner with the given engine configuration.
    #[instrument(skip_all)]
    pub async fn new(config: EngineConfig) -> Result<Self, EngineError> {
        let engine = Arc::new(OpenHumanEngine::new(config.clone()).await?);
        Ok(Self { engine, config })
    }

    /// Run a single WorkItem through OpenHuman.
    ///
    /// Takes the work item's objective and context, delegates to OpenHuman,
    /// and returns a structured result that can be mapped back into CrabJar's
    /// status/observation model.
    #[instrument(skip_all)]
    pub async fn run_work_item(
        &self,
        work_item_id: Uuid,
        objective: &str,
        context: Option<&str>,
    ) -> Result<WorkItemResult, EngineError> {
        info!(
            work_item_id = %work_item_id,
            "Starting WorkItem execution via OpenHuman"
        );

        let mut turn_input = TurnInput::new(objective);
        if let Some(ctx) = context {
            turn_input = turn_input.with_context(ctx);
        }
        // Use max turns from config as timeout proxy
        turn_input.timeout_secs = self.config.max_turns_per_session as u64 * 60;

        let start = std::time::Instant::now();
        let mut total_tokens: u64 = 0;
        let mut all_tool_calls = vec![];
        let mut turns_executed: u32 = 0;
        let mut last_response = String::new();

        // Single turn for now (OpenHuman handles its own internal loop)
        match self.engine.run_turn(turn_input).await {
            Ok(output) => {
                turns_executed += 1;
                total_tokens += output.tokens_used.unwrap_or(0);
                all_tool_calls.extend(output.tool_calls);
                last_response = output.response;

                // Determine status from exit code and response
                let status = match output.exit_code {
                    Some(0) => WorkItemStatus::Completed,
                    Some(_) => WorkItemStatus::Failed,
                    None => WorkItemStatus::PartiallyCompleted,
                };

                Ok(WorkItemResult {
                    work_item_id,
                    status,
                    summary: last_response,
                    tool_calls: all_tool_calls,
                    total_tokens,
                    total_duration_ms: output.duration_ms,
                    turns_executed,
                })
            }
            Err(e) => {
                tracing::error!(work_item_id = %work_item_id, error = %e, "WorkItem execution failed");
                Ok(WorkItemResult {
                    work_item_id,
                    status: WorkItemStatus::Failed,
                    summary: format!("Execution failed: {}", e),
                    tool_calls: all_tool_calls,
                    total_tokens,
                    total_duration_ms: start.elapsed().as_millis() as u64,
                    turns_executed,
                })
            }
        }
    }

    /// Get the underlying engine for direct access.
    pub fn engine(&self) -> &Arc<OpenHumanEngine> {
        &self.engine
    }

    /// Shutdown the engine gracefully.
    pub async fn shutdown(&self) -> Result<(), EngineError> {
        self.engine.shutdown().await
    }
}
