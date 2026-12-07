//! The OpenHuman execution engine wrapped with CrabJar safety/observability.
//!
//! # Phase 1 Architecture (Subprocess Mode)
//!
//! Runs `openhuman-cli` as a managed subprocess, similar to how
//! `hermes-wrapper` runs hermes-agent. This avoids native library
//! conflicts (rusqlite/libsqlite3-sys version mismatch between
//! CrabJar and OpenHuman) and provides process isolation.
//!
//! ```text
//! CrabJar Host ──► OpenHumanEngine ──► openhuman-cli (subprocess)
//!                    │                        │
//!                    ├── GuardLayer ◄─────────┤  Tool calls via JSON events
//!                    └── TelemetrySink ◄──────┘  Turn events → DAGR spans
//! ```
//!
//! # Phase 2 Architecture (Direct Linking)
//!
//! Once rusqlite versions are aligned across CrabJar + mirror-log,
//! switch to `openhuman-embed` for tighter integration with
//! in-process guard interception and telemetry callbacks.

use std::time::Instant;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tracing::{debug, info, instrument, warn};
use uuid::Uuid;

use crate::config::EngineConfig;
use crate::error::EngineError;

/// Input for a single agent turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnInput {
    /// The objective or user message for this turn.
    pub objective: String,

    /// Optional context to include (files, prior results, etc.)
    pub context: Option<String>,

    /// Turn identifier (auto-generated if None).
    pub turn_id: Option<Uuid>,

    /// Timeout for this turn in seconds.
    pub timeout_secs: u64,
}

impl TurnInput {
    pub fn new(objective: impl Into<String>) -> Self {
        Self {
            objective: objective.into(),
            context: None,
            turn_id: Some(Uuid::new_v4()),
            timeout_secs: 300,
        }
    }

    pub fn with_context(mut self, context: impl Into<String>) -> Self {
        self.context = Some(context.into());
        self
    }
}

/// Output from a single agent turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnOutput {
    pub turn_id: Uuid,
    pub response: String,
    pub tool_calls: Vec<ToolCallRecord>,
    pub tokens_used: Option<u64>,
    pub duration_ms: u64,
    /// Exit code from the OpenHuman process.
    pub exit_code: Option<i32>,
}

/// Record of a tool call made during a turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub tool_name: String,
    pub arguments: serde_json::Value,
    pub result_preview: String,
    pub duration_ms: u64,
    /// Whether CrabJar guard layer approved this call.
    pub guard_approved: bool,
}

/// Trait for execution engines that CrabJar can delegate to.
#[async_trait]
pub trait AgentEngine: Send + Sync {
    /// Run a single agent turn.
    async fn run_turn(&self, input: TurnInput) -> Result<TurnOutput, EngineError>;

    /// Get engine metadata (name, version, capabilities).
    fn metadata(&self) -> EngineMetadata;

    /// Gracefully shut down the engine.
    async fn shutdown(&self) -> Result<(), EngineError>;
}

/// Metadata about an execution engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineMetadata {
    pub name: String,
    pub version: String,
    pub capabilities: Vec<String>,
}

/// The OpenHuman-backed execution engine (subprocess mode).
#[derive(Debug)]
pub struct OpenHumanEngine {
    config: EngineConfig,
    /// Path to the openhuman-cli binary.
    cli_path: String,
}

impl OpenHumanEngine {
    /// Create a new engine instance.
    #[instrument(skip_all)]
    pub async fn new(config: EngineConfig) -> Result<Self, EngineError> {
        info!(
            workspace = %config.workspace,
            provider_kind = %config.provider.kind,
            model = %config.provider.model,
            guard_enabled = config.enable_guard_bridge,
            "Initializing OpenHumanEngine (subprocess mode)"
        );

        // Validate workspace exists
        if !std::path::Path::new(&config.workspace).exists() {
            return Err(EngineError::Config(format!(
                "Workspace does not exist: {}",
                config.workspace
            )));
        }

        // Find openhuman-core binary (config > env var > PATH)
        let cli_path = match config.cli_path.clone() {
            Some(path) => path,
            None => std::env::var("OPENHUMAN_CLI_PATH")
                .or_else(|_| {
                    which::which("openhuman-core")
                        .map(|p| p.to_string_lossy().into_owned())
                })
                .or_else(|_| {
                    which::which("openhuman-cli")
                        .map(|p| p.to_string_lossy().into_owned())
                })
                .or_else(|_| {
                    which::which("openhuman")
                        .map(|p| p.to_string_lossy().into_owned())
                })
                .map_err(|_| {
                    EngineError::Config(
                        "openhuman-core not found. Set OPENHUMAN_CLI_PATH or config.cli_path."
                            .into(),
                    )
                })?,
        };

        info!(cli_path = %cli_path, "Located OpenHuman CLI");

        Ok(Self {
            config,
            cli_path,
        })
    }

    /// Run a turn by spawning openhuman-cli as a subprocess.
    #[instrument(skip_all)]
    /// Execute a turn by invoking `openhuman-core call --method openhuman.agent_chat`.
    #[instrument(skip_all)]
    async fn run_turn_subprocess(&self, input: TurnInput) -> Result<TurnOutput, EngineError> {
        let turn_id = input.turn_id.unwrap_or_else(Uuid::new_v4);
        let start = Instant::now();

        info!(turn_id = %turn_id, "Starting OpenHuman turn via CLI call");

        // Build the params JSON for openhuman.agent_chat
        let mut prompt = input.objective.clone();
        if let Some(ctx) = &input.context {
            prompt.push_str("\n\nContext:\n");
            prompt.push_str(ctx);
        }

        let params = serde_json::json!({
            "message": prompt,
        });

        // Build the command: openhuman-core call --method openhuman.agent_chat --params '<json>'
        let mut cmd = Command::new(&self.cli_path);
        cmd.arg("call")
            .arg("--method")
            .arg("openhuman.agent_chat")
            .arg("--params")
            .arg(params.to_string());

        // Set working directory
        cmd.current_dir(&self.config.workspace);

        // Configure provider via environment variables
        cmd.env("OPENHUMAN_DEFAULT_MODEL", &self.config.provider.model);
        cmd.env("OPENHUMAN_WORKSPACE", &self.config.workspace);
        if let Some(api_key) = &self.config.provider.api_key {
            cmd.env("OPENAI_API_KEY", api_key);
        }

        // Spawn with timeout
        debug!(turn_id = %turn_id, "Spawning openhuman-core call process");

        let output = tokio::time::timeout(
            std::time::Duration::from_secs(input.timeout_secs),
            cmd.output(),
        )
        .await
        .map_err(|_| EngineError::MaxStepsExceeded { max_steps: input.timeout_secs })?
        .map_err(|e| EngineError::Runtime(format!("Failed to spawn openhuman-core: {}", e)))?;

        let duration_ms = start.elapsed().as_millis() as u64;
        let exit_code = output.status.code();

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!(turn_id = %turn_id, exit_code = ?exit_code, "openhuman-core call failed");
            return Err(EngineError::Runtime(format!(
                "openhuman-core exited with {:?}: {}",
                exit_code, stderr.trim()
            )));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);

        // Parse OpenHuman's JSON response format:
        // { "logs": [...], "result": { ... actual response ... } }
        let response = match serde_json::from_str::<serde_json::Value>(&stdout) {
            Ok(json) => {
                // Extract the result field (contains the actual chat response)
                let result_val = &json["result"];

                // The result could be a string or an object with content/message fields
                let response_text = if let Some(s) = result_val.as_str() {
                    s.to_string()
                } else if let Some(content) = result_val["content"].as_str() {
                    content.to_string()
                } else if let Some(message) = result_val["message"].as_str() {
                    message.to_string()
                } else if let Some(text) = result_val["text"].as_str() {
                    text.to_string()
                } else {
                    // Fallback: serialize the whole result
                    serde_json::to_string_pretty(result_val).unwrap_or_else(|_| stdout.trim().to_string())
                };

                TurnOutput {
                    turn_id,
                    response: response_text,
                    tool_calls: vec![], // Phase 1: no tool call extraction from CLI output
                    tokens_used: None,  // Phase 1: not exposed via CLI
                    duration_ms,
                    exit_code,
                }
            }
            Err(_) => {
                // Fallback: treat stdout as plain text response
                TurnOutput {
                    turn_id,
                    response: stdout.trim().to_string(),
                    tool_calls: vec![],
                    tokens_used: None,
                    duration_ms,
                    exit_code,
                }
            }
        };

        info!(
            turn_id = %turn_id,
            duration_ms = response.duration_ms,
            "OpenHuman turn completed"
        );

        Ok(response)
    }
}

#[async_trait]
impl AgentEngine for OpenHumanEngine {
    async fn run_turn(&self, input: TurnInput) -> Result<TurnOutput, EngineError> {
        self.run_turn_subprocess(input).await
    }

    fn metadata(&self) -> EngineMetadata {
        EngineMetadata {
            name: "openhuman".into(),
            version: "0.1.0-spike-subprocess".into(),
            capabilities: vec![
                "rlm-compression".into(),
                "jev-tool-search".into(),
                "mcp-tools".into(),
                "skills".into(),
                "subprocess-isolation".into(),
            ],
        }
    }

    async fn shutdown(&self) -> Result<(), EngineError> {
        info!("Shutting down OpenHumanEngine (no persistent state in subprocess mode)");
        Ok(())
    }
}
