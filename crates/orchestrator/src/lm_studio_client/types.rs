//! Types for the Unsloth Studio client: endpoints, config, and unified message types.

use serde::{Deserialize, Serialize};
use std::env;

// ---------------------------------------------------------------------------
// Endpoint selection
// ---------------------------------------------------------------------------

/// Which Unsloth Studio endpoint to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnslothStudioEndpoint {
    /// Native `/api/v1/chat` endpoint — supports stateful chat.
    Native,
    /// OpenAI-compatible `/v1/chat/completions` endpoint.
    Openai,
    /// Anthropic-compatible `/v1/messages` endpoint.
    Anthropic,
    /// Mistral.rs serve OpenAI-compatible endpoint.
    MistralRsServe,
}

impl UnslothStudioEndpoint {
    /// Parses from environment variable `UNSLOTH_STUDIO_ENDPOINT` (or `LM_STUDIO_ENDPOINT` for backward compat).
    /// Defaults to `Openai` if not set or unrecognized.
    pub fn from_env() -> Self {
        let endpoint_val = env::var("UNSLOTH_STUDIO_ENDPOINT")
            .or_else(|_| env::var("LM_STUDIO_ENDPOINT"))
            .ok();
        match endpoint_val.as_deref() {
            Some("native") => Self::Native,
            Some("openai") => Self::Openai,
            Some("anthropic") => Self::Anthropic,
            Some("mistralrs") => Self::MistralRsServe,
            _ => Self::Openai,
        }
    }

    /// Returns the URL path for this endpoint.
    pub fn path(&self) -> &'static str {
        match self {
            Self::Native => "/api/v1/chat",
            Self::Openai => "/v1/chat/completions",
            Self::Anthropic => "/v1/messages",
            Self::MistralRsServe => "/v1/chat/completions",
        }
    }

    /// Returns the display name.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Openai => "openai-compat",
            Self::Anthropic => "anthropic-compat",
            Self::MistralRsServe => "mistralrs-serve",
        }
    }
}

// ---------------------------------------------------------------------------
// Backend selection
// ---------------------------------------------------------------------------

/// Which inference backend an agent session is talking to.
///
/// Lives here (next to `UnslothStudioConfig`) because the client config owns
/// the backend identity; `orchestrator::backend` re-exports it so existing
/// import paths keep working.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BackendKind {
    /// Unsloth Studio (native / OpenAI-compat / Anthropic-compat endpoints).
    #[default]
    UnslothStudio,
    /// pesti-server — pure-Rust inference server, OpenAI-compatible API
    /// (`/v1/chat/completions`, `/v1/models`, `/v1/models/load|unload`, `/health`).
    Pesti,
}

impl std::fmt::Display for BackendKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnslothStudio => write!(f, "unsloth-studio"),
            Self::Pesti => write!(f, "pesti"),
        }
    }
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Default pesti-server URL when `CRABJAR_INFERENCE_BACKEND=pesti` is set
/// without an explicit `PESTI_SERVER_URL`.
pub const DEFAULT_PESTI_URL: &str = "http://127.0.0.1:8085";

/// Configuration for connecting to Unsloth Studio.
#[derive(Debug, Clone)]
pub struct UnslothStudioConfig {
    /// Base URL of the Unsloth Studio server (e.g. `http://127.0.0.1:8081`).
    pub base_url: String,
    /// Base URL for mistral.rs serve (overrides `base_url` when endpoint is `MistralRsServe`).
    pub serve_base_url: Option<String>,
    /// Which endpoint to use.
    pub endpoint: UnslothStudioEndpoint,
    /// API token for authentication (optional).
    ///
    /// Sent as BOTH `Authorization: Bearer <token>` and `x-api-key: ***
    /// Backends are not uniform: Unsloth Studio / LM Studio accept Bearer and
    /// ignore extra headers; Strata rejects Bearer (401) and requires x-api-key
    /// (measured 2026-12-11). Sending both makes one token work everywhere.
    pub api_token: Option<String>,
    /// Default model to use if not specified in a request.
    pub default_model: String,
    /// Default context length in tokens.
    pub default_context_length: Option<i64>,
    /// Default temperature.
    pub default_temperature: Option<f64>,
    /// Default max output tokens.
    pub default_max_output_tokens: Option<i64>,
    /// Which inference backend this config points at.
    ///
    /// Set automatically by [`UnslothStudioConfig::from_env`] when
    /// `PESTI_SERVER_URL` is set or `CRABJAR_INFERENCE_BACKEND=pesti`.
    pub backend: BackendKind,
}

impl UnslothStudioConfig {
    /// Loads configuration from environment variables.
    ///
    /// Backend selection: `PESTI_SERVER_URL` (or `CRABJAR_INFERENCE_BACKEND=pesti`)
    /// routes to a pesti-server via its OpenAI-compatible endpoint; otherwise the
    /// Unsloth Studio defaults apply.
    pub fn from_env() -> Self {
        // I1 pesti seam: pesti-server only speaks the OpenAI-compatible protocol,
        // so selecting it forces the Openai endpoint regardless of
        // UNSLOTH_STUDIO_ENDPOINT.
        let pesti_url = env::var("PESTI_SERVER_URL").ok();
        let backend_flag = env::var("CRABJAR_INFERENCE_BACKEND")
            .ok()
            .map(|v| v.to_ascii_lowercase());

        let (backend, base_url, endpoint) =
            if pesti_url.is_some() || backend_flag.as_deref() == Some("pesti") {
                (
                    BackendKind::Pesti,
                    pesti_url.unwrap_or_else(|| DEFAULT_PESTI_URL.to_string()),
                    UnslothStudioEndpoint::Openai,
                )
            } else {
                (
                    BackendKind::UnslothStudio,
                    env::var("UNSLOTH_STUDIO_URL")
                        .or_else(|_| env::var("LM_STUDIO_URL"))
                        .unwrap_or_else(|_| "http://127.0.0.1:8081".to_string()),
                    UnslothStudioEndpoint::from_env(),
                )
            };

        let serve_base_url = env::var("MISTRALRS_SERVE_URL").ok();

        let api_token = env::var("LM_API_TOKEN").ok();

        let default_model = env::var("UNSLOTH_STUDIO_MODEL")
            .or_else(|_| env::var("LM_STUDIO_MODEL"))
            .unwrap_or_else(|_| "local-model".to_string());

        let default_context_length = env::var("UNSLOTH_STUDIO_CONTEXT_LENGTH")
            .or_else(|_| env::var("LM_STUDIO_CONTEXT_LENGTH"))
            .ok()
            .and_then(|v| v.parse::<i64>().ok());

        let default_temperature = env::var("UNSLOTH_STUDIO_TEMPERATURE")
            .or_else(|_| env::var("LM_STUDIO_TEMPERATURE"))
            .ok()
            .and_then(|v| v.parse::<f64>().ok());

        let default_max_output_tokens = env::var("UNSLOTH_STUDIO_MAX_OUTPUT_TOKENS")
            .or_else(|_| env::var("LM_STUDIO_MAX_OUTPUT_TOKENS"))
            .ok()
            .and_then(|v| v.parse::<i64>().ok());

        Self {
            base_url,
            serve_base_url,
            endpoint,
            api_token,
            default_model,
            default_context_length,
            default_temperature,
            default_max_output_tokens,
            backend,
        }
    }

    /// Returns the full URL for the configured endpoint.
    ///
    /// Uses `serve_base_url` when the endpoint is `MistralRsServe`,
    /// otherwise falls back to `base_url`.
    pub fn endpoint_url(&self) -> String {
        let base = match self.endpoint {
            UnslothStudioEndpoint::MistralRsServe => {
                self.serve_base_url.as_deref().unwrap_or(&self.base_url)
            }
            _ => &self.base_url,
        };
        format!("{}{}", base, self.endpoint.path())
    }
}

// ---------------------------------------------------------------------------
// Model management (pesti-server /v1/models*, OpenAI-compatible listing)
// ---------------------------------------------------------------------------

/// A model entry from `GET /v1/models` (OpenAI-compatible list shape).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    /// Model identifier (e.g. GGUF filename or repo id).
    pub id: String,
    /// Object type — always `"model"` in the OpenAI list shape.
    #[serde(default)]
    pub object: String,
    /// Creation timestamp (unix seconds) when provided.
    #[serde(default)]
    pub created: Option<i64>,
    /// Owner label when provided (pesti reports `"pesti"`).
    #[serde(default)]
    pub owned_by: Option<String>,
}

/// Request body for `POST /v1/models/load` (pesti-server).
#[derive(Debug, Clone, Serialize)]
pub struct ModelLoadRequest {
    /// Path to the model file (GGUF) on the server host.
    pub model_path: String,
    /// Optional explicit model id; derived from the filename when omitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
}

/// Response from `POST /v1/models/load` (pesti-server `ModelStatus`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelLoadStatus {
    /// Model id the server registered.
    pub id: String,
    /// Resolved model path on the server.
    #[serde(default)]
    pub path: Option<String>,
    /// Load timestamp (unix seconds) when reported.
    #[serde(default)]
    pub loaded_at: Option<i64>,
    /// Status string — `"loaded"` on success.
    #[serde(default)]
    pub status: String,
}

/// Response from `POST /v1/models/unload` (pesti-server).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelUnloadStatus {
    /// Model id that was unloaded.
    pub id: String,
    /// Status string — `"unloaded"` on success.
    #[serde(default)]
    pub status: String,
}

// ---------------------------------------------------------------------------
// Unified request/response types
// ---------------------------------------------------------------------------

/// A unified chat message that works across all endpoints.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnifiedMessage {
    /// The role of the message.
    pub role: MessageRole,
    /// The content of the message.
    pub content: String,
}

/// Message role in a chat conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    System,
    User,
    Assistant,
}

/// A unified chat request that works across all endpoints.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnifiedChatRequest {
    /// Model to use (overrides config default if set).
    pub model: String,
    /// The message to send.
    pub input: UnifiedMessage,
    /// System prompt (optional).
    pub system_prompt: Option<String>,
    /// Temperature (overrides config default if set).
    pub temperature: Option<f64>,
    /// Top P (overrides config default if set).
    pub top_p: Option<f64>,
    /// Max output tokens (overrides config default if set).
    pub max_output_tokens: Option<i64>,
    /// Context length in tokens (overrides config default if set).
    pub context_length: Option<i64>,
    /// Previous response ID for stateful continuation (native endpoint).
    pub previous_response_id: Option<String>,
    /// Whether to store the chat (native endpoint).
    pub store: Option<bool>,
    /// Reasoning setting.
    pub reasoning: Option<ReasoningLevel>,
}

impl UnifiedChatRequest {
    /// Builds a request from config defaults, overriding with explicit values.
    pub fn from_config(
        config: &UnslothStudioConfig,
        user_input: String,
        previous_response_id: Option<String>,
    ) -> Self {
        Self {
            model: config.default_model.clone(),
            input: UnifiedMessage {
                role: MessageRole::User,
                content: user_input,
            },
            system_prompt: None,
            temperature: config.default_temperature,
            top_p: None,
            max_output_tokens: config.default_max_output_tokens,
            context_length: config.default_context_length,
            previous_response_id,
            store: Some(true),
            reasoning: None,
        }
    }
}

/// Reasoning level for the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningLevel {
    Off,
    Low,
    Medium,
    High,
    On,
}

/// A unified chat response that works across all endpoints.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnifiedChatResponse {
    /// The model instance that generated the response.
    pub model_instance_id: String,
    /// The output from the model.
    pub output: Vec<UnifiedOutputItem>,
    /// Token usage statistics.
    pub stats: Option<UnifiedStats>,
    /// Response ID for stateful continuation (native endpoint).
    pub response_id: Option<String>,
}

/// An output item from the model.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum UnifiedOutputItem {
    /// A text message from the model.
    Message { content: String },
    /// A tool call made by the model.
    ToolCall {
        tool: String,
        arguments: serde_json::Value,
        output: Option<String>,
        provider_info: Option<ToolProviderInfo>,
    },
    /// Reasoning content from the model.
    Reasoning { content: String },
    /// An invalid tool call.
    InvalidToolCall {
        reason: String,
        metadata: Option<serde_json::Value>,
        tool_name: Option<String>,
        provider_info: Option<ToolProviderInfo>,
    },
}

/// Information about a tool provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolProviderInfo {
    /// The provider type.
    pub provider_type: String,
    /// Plugin ID (for plugin type).
    pub plugin_id: Option<String>,
    /// Server label (for ephemeral MCP type).
    pub server_label: Option<String>,
}

/// Token usage statistics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnifiedStats {
    /// Input tokens consumed.
    pub input_tokens: i64,
    /// Total output tokens generated.
    pub total_output_tokens: i64,
    /// Reasoning output tokens.
    pub reasoning_output_tokens: Option<i64>,
    /// Tokens per second.
    pub tokens_per_second: Option<f64>,
    /// Time to first token in seconds.
    pub time_to_first_token_seconds: Option<f64>,
    /// Model load time in seconds (if applicable).
    pub model_load_time_seconds: Option<f64>,
}
