//! Types for model discovery: endpoint config, probe results, model entries.

use serde::{Deserialize, Serialize};

/// One inference endpoint to probe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EndpointConfig {
    /// Display name (defaults to host:port for `--endpoint` flags).
    pub name: String,
    /// Base URL, e.g. `http://127.0.0.1:8888`.
    pub url: String,
    /// Env var name holding the API key/token (optional).
    #[serde(default)]
    pub api_key_env: Option<String>,
}

/// Parsed `models.toml` shape: a list of `[[endpoint]]` tables.
#[derive(Debug, Deserialize, Default)]
pub struct ModelsFile {
    #[serde(default)]
    pub endpoint: Vec<EndpointConfig>,
}

/// A single model entry from `/v1/models` `data[]`.
///
/// `loaded`, `quant`, and `context_length` are Unsloth Studio extensions;
/// other OpenAI-compatible servers may omit them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelEntry {
    pub id: String,
    #[serde(default)]
    pub owned_by: Option<String>,
    #[serde(default)]
    pub loaded: Option<bool>,
    #[serde(default)]
    pub quant: Option<String>,
    #[serde(default)]
    pub context_length: Option<u64>,
}

/// Outcome of probing one endpoint. Serialized as a tagged enum so agents
/// can match on `"status"` without parsing prose.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ProbeStatus {
    /// 2xx with a parseable `data[]` body.
    Up { model_count: usize },
    /// 401/403 — endpoint is alive but the key is missing, wrong, or expired.
    AuthFailed,
    /// Connection refused / timeout / DNS failure.
    Unreachable,
    /// Some other non-2xx status.
    Http { code: u16 },
    /// 2xx but the body was not valid JSON or lacked `data[]`.
    BadBody,
}

impl ProbeStatus {
    /// Short label for TUI rendering.
    pub fn label(&self) -> &'static str {
        match self {
            ProbeStatus::Up { .. } => "up",
            ProbeStatus::AuthFailed => "auth failed",
            ProbeStatus::Unreachable => "unreachable",
            ProbeStatus::Http { .. } => "http error",
            ProbeStatus::BadBody => "bad body",
        }
    }
}

/// Full probe result for one endpoint.
#[derive(Debug, Clone, Serialize)]
pub struct ProbeResult {
    pub name: String,
    pub url: String,
    #[serde(flatten)]
    pub status: ProbeStatus,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Hint shown when auth failed (names the env var to set, never its value).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub latency_ms: u64,
}
