/// Unified inference backend abstraction.
///
/// Currently supports Unsloth Studio via the `lm_studio_client` module.
/// Native inference was moved to the PESTI portable execution substrate.
pub use lm_studio_client::UnifiedChatResponse;

use crate::lm_studio_client;

pub mod metrics;
pub use self::metrics::InferenceMetrics;

// ---------------------------------------------------------------------------
// Trait + enum
// ---------------------------------------------------------------------------

/// Inference backend trait — the unified interface for all LLM backends.
#[async_trait::async_trait]
pub trait InferenceBackend: Send + Sync {
    /// Send a chat request and return the response with inference metrics.
    async fn generate(
        &mut self,
        user_input: String,
    ) -> Result<(UnifiedChatResponse, InferenceMetrics), InferenceError>;

    /// Extract text content from a response.
    fn extract_text(&self, response: &UnifiedChatResponse) -> String;

    /// Extract tool calls from a response.
    fn extract_tool_calls(
        &self,
        response: &UnifiedChatResponse,
    ) -> Vec<lm_studio_client::ToolCallInfo>;

    /// Create a new session with an optional system prompt.
    #[allow(dead_code)]
    fn create_session(
        &mut self,
        system_prompt: Option<String>,
    ) -> Result<String, lm_studio_client::SessionError>;

    /// Load an existing session by ID.
    #[allow(dead_code)]
    fn load_session(&mut self, session_id: &str) -> Result<(), lm_studio_client::SessionError>;

    /// Save the current session state.
    #[allow(dead_code)]
    fn save_session(&self) -> Result<(), lm_studio_client::SessionError>;

    /// Returns which backend this is.
    fn kind(&self) -> BackendKind;

    /// Lists models the backend currently has loaded (`GET /v1/models`).
    ///
    /// For pesti-server this is the set of *loaded* models — use
    /// [`InferenceBackend::load_model`] to move a model into memory first.
    #[allow(dead_code)] // seam API for placement decisions (I1)
    async fn list_models(&self) -> Result<Vec<lm_studio_client::ModelInfo>, InferenceError>;

    /// Loads a model into the backend's memory (pesti `/v1/models/load`).
    #[allow(dead_code)] // seam API for placement decisions (I1)
    async fn load_model(
        &mut self,
        model_path: &str,
        model_id: Option<&str>,
    ) -> Result<lm_studio_client::ModelLoadStatus, InferenceError>;

    /// Unloads a model from the backend (pesti `/v1/models/unload`).
    #[allow(dead_code)] // seam API for placement decisions (I1)
    async fn unload_model(
        &mut self,
        model: &str,
    ) -> Result<lm_studio_client::ModelUnloadStatus, InferenceError>;
}

/// Which inference backend is in use.
///
/// Defined in [`lm_studio_client`] (the config owns backend identity) and
/// re-exported here so existing `backend::BackendKind` paths keep working.
pub use lm_studio_client::BackendKind;

/// Errors from inference backend operations.
#[allow(dead_code)]
#[allow(clippy::enum_variant_names)]
#[derive(Debug, thiserror::Error)]
pub enum InferenceError {
    #[error("backend request failed: {0}")]
    RequestError(String),

    #[error("response parse error: {0}")]
    ParseError(String),

    #[error("backend error: {0}")]
    BackendError(String),

    #[error("session error: {0}")]
    SessionError(String),
}

// ---------------------------------------------------------------------------
// UnslothStudioClient adapter — implements InferenceBackend for the existing client
// ---------------------------------------------------------------------------

#[async_trait::async_trait]
impl InferenceBackend for lm_studio_client::UnslothStudioClient {
    async fn generate(
        &mut self,
        user_input: String,
    ) -> Result<(UnifiedChatResponse, InferenceMetrics), InferenceError> {
        let start = std::time::Instant::now();
        let response = self
            .chat(user_input)
            .await
            .map_err(|e| InferenceError::RequestError(e.to_string()))?;
        let latency_ms = start.elapsed().as_millis() as u64;

        // Use real token counts from Unsloth Studio API stats when available,
        // fall back to estimation otherwise.
        let (tokens_in, tokens_out) = match response.stats {
            Some(ref s) => (s.input_tokens as u32, s.total_output_tokens as u32),
            None => {
                let content = self.extract_text(&response);
                (0, estimate_tokens(&content))
            }
        };

        // Use the model instance ID from the response if available.
        let model_id = if response.model_instance_id.is_empty() {
            self.kind().to_string()
        } else {
            response.model_instance_id.clone()
        };

        let metrics = InferenceMetrics::new(tokens_in, tokens_out, model_id, latency_ms);

        // Calculate cost based on tokens and model (approximate)
        let _cost_cents = metrics.estimated_cost_cents();

        Ok((response, metrics))
    }

    fn extract_text(&self, response: &UnifiedChatResponse) -> String {
        self.extract_text(response)
    }

    fn extract_tool_calls(
        &self,
        response: &UnifiedChatResponse,
    ) -> Vec<lm_studio_client::ToolCallInfo> {
        self.extract_tool_calls(response)
    }

    fn create_session(
        &mut self,
        system_prompt: Option<String>,
    ) -> Result<String, lm_studio_client::SessionError> {
        self.create_session(system_prompt)
    }

    fn load_session(&mut self, session_id: &str) -> Result<(), lm_studio_client::SessionError> {
        self.load_session(session_id)
    }

    fn save_session(&self) -> Result<(), lm_studio_client::SessionError> {
        self.save_session()
    }

    fn kind(&self) -> BackendKind {
        self.backend_kind()
    }

    // Seam API for placement decisions (I1 pesti-inference-backend): consumed
    // by the future scheduler / agent-startup wiring. Unused in the binary
    // today — exercised by unit tests and the trait object's vtable.
    #[allow(dead_code)]
    async fn list_models(&self) -> Result<Vec<lm_studio_client::ModelInfo>, InferenceError> {
        lm_studio_client::UnslothStudioClient::list_models(self)
            .await
            .map_err(map_client_error)
    }

    #[allow(dead_code)]
    async fn load_model(
        &mut self,
        model_path: &str,
        model_id: Option<&str>,
    ) -> Result<lm_studio_client::ModelLoadStatus, InferenceError> {
        lm_studio_client::UnslothStudioClient::load_model(self, model_path, model_id)
            .await
            .map_err(map_client_error)
    }

    #[allow(dead_code)]
    async fn unload_model(
        &mut self,
        model: &str,
    ) -> Result<lm_studio_client::ModelUnloadStatus, InferenceError> {
        lm_studio_client::UnslothStudioClient::unload_model(self, model)
            .await
            .map_err(map_client_error)
    }
}

/// Maps client-layer errors onto the backend seam's error type.
///
/// HTTP failures (including pesti's "model not loaded" responses) become
/// [`InferenceError::BackendError`] with status and body preserved — callers
/// never see a silent fallback.
#[allow(dead_code)] // seam API for placement decisions (I1); see above
fn map_client_error(e: lm_studio_client::UnslothStudioError) -> InferenceError {
    use lm_studio_client::UnslothStudioError;
    match e {
        UnslothStudioError::RequestError(msg) => InferenceError::RequestError(msg),
        UnslothStudioError::ParseError(msg) => InferenceError::ParseError(msg),
        UnslothStudioError::HttpError {
            status,
            body,
            endpoint,
        } => InferenceError::BackendError(format!("[{} {}] {}", endpoint, status, body)),
        UnslothStudioError::SessionError(msg) => InferenceError::SessionError(msg),
        other => InferenceError::BackendError(other.to_string()),
    }
}

/// Rough token estimate: ~4 chars per token for English.
fn estimate_tokens(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    ((text.len() as f64) / 4.0).ceil() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_error_maps_to_backend_error_with_status_and_body() {
        // AC3: pesti's "model not loaded" style responses keep status + body
        // through the seam mapping — no silent fallback.
        let e = lm_studio_client::UnslothStudioError::HttpError {
            status: 404,
            body: r#"{"error":"model not loaded"}"#.to_string(),
            endpoint: "pesti:/v1/models/unload".to_string(),
        };
        match map_client_error(e) {
            InferenceError::BackendError(msg) => {
                assert!(msg.contains("404"), "status preserved: {}", msg);
                assert!(msg.contains("model not loaded"), "body preserved: {}", msg);
            }
            other => panic!("expected BackendError, got {:?}", other),
        }
    }

    #[test]
    fn request_error_maps_to_request_error() {
        let e = lm_studio_client::UnslothStudioError::RequestError("connection refused".into());
        assert!(matches!(
            map_client_error(e),
            InferenceError::RequestError(_)
        ));
    }
}
