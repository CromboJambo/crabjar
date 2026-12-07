//! Configuration for the OpenHuman execution engine.

use serde::{Deserialize, Serialize};

/// Configuration for creating an OpenHumanEngine instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineConfig {
    /// Working directory for the agent's turns.
    pub workspace: String,

    /// Provider configuration (model endpoint, etc.)
    pub provider: ProviderConfig,

    /// Guard scope identifier for trust layer tracking.
    pub guard_scope: String,

    /// Whether to enable the CrabJar guard dual-gate.
    pub enable_guard_bridge: bool,

    /// Telemetry sink identifier (for DAGR span routing).
    pub telemetry_sink: Option<String>,

    /// Maximum turns per session before forced review.
    pub max_turns_per_session: u32,

    /// Path to openhuman-cli binary (overrides PATH lookup).
    pub cli_path: Option<String>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            workspace: std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| ".".into()),
            provider: ProviderConfig::default(),
            guard_scope: "default".into(),
            enable_guard_bridge: true,
            telemetry_sink: None,
            max_turns_per_session: 50,
            cli_path: None,
        }
    }
}

/// Provider configuration for LLM inference.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Provider type: "openai-compatible", "anthropic", etc.
    pub kind: String,

    /// API endpoint URL.
    pub endpoint: String,

    /// Model name/identifier.
    pub model: String,

    /// Optional API key (or env var reference like "$OPENAI_API_KEY").
    pub api_key: Option<String>,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl ProviderConfig {
    /// Build from standard INFERENCE_* environment variables.
    pub fn from_env() -> Self {
        Self {
            kind: "openai-compatible".into(),
            endpoint: std::env::var("INFERENCE_ENDPOINT")
                .unwrap_or_else(|_| "http://localhost:8081/v1".into()),
            model: std::env::var("INFERENCE_MODEL")
                .unwrap_or_else(|_| "gpt-4o-mini".into()),
            api_key: std::env::var("INFERENCE_API_KEY").ok(),
        }
    }
}
