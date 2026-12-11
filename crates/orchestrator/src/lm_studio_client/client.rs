//! The unified Unsloth Studio client that abstracts endpoint differences.
//!
//! Every outbound prompt is wrapped in a `PromptEnvelope` before sending,
//! providing instruction-hijack defense and provenance tracking.

use super::endpoints::{anthropic, native, openai};
use super::error::{ToolCallInfo, UnslothStudioError};
use super::prompt_types::{PromptEnvelope, SourceLabel};
use super::prompt_validator::PromptValidator;
use super::session::{SessionError, SessionState, SessionStore};
use super::types::*;
use tracing::{info, warn};

/// The unified Unsloth Studio client that abstracts endpoint differences.
///
/// It routes requests to the configured endpoint and converts responses
/// to the unified format so the orchestrator doesn't need to know which
/// endpoint it's talking to.
#[derive(Debug)]
pub struct UnslothStudioClient {
    /// Configuration.
    config: UnslothStudioConfig,
    /// HTTP client.
    http_client: reqwest::Client,
    /// Session state for stateful continuation.
    session: SessionState,
    /// Session store for persistence.
    session_store: Option<SessionStore>,
    /// Current session ID.
    current_session_id: Option<String>,
}

impl UnslothStudioClient {
    /// Creates a new client from environment configuration.
    pub fn from_env() -> Self {
        let config = UnslothStudioConfig::from_env();
        let http_client = reqwest::Client::new();
        let session = SessionState::new();

        Self {
            config,
            http_client,
            session,
            session_store: None,
            current_session_id: None,
        }
    }

    /// Creates a new client with explicit configuration.
    pub fn new(config: UnslothStudioConfig) -> Self {
        let http_client = reqwest::Client::new();
        let session = SessionState::new();

        Self {
            config,
            http_client,
            session,
            session_store: None,
            current_session_id: None,
        }
    }

    /// Returns which inference backend this client is configured for.
    pub fn backend_kind(&self) -> BackendKind {
        self.config.backend
    }

    // -----------------------------------------------------------------------
    // Model management (I1 pesti seam)
    // -----------------------------------------------------------------------
    //
    // These hit pesti-server's management API (`/v1/models`, `/v1/models/load`,
    // `/v1/models/unload`) and the OpenAI-compatible listing shape that Unsloth
    // Studio also exposes. Non-2xx responses (including pesti's "model not
    // loaded" errors) surface as typed `UnslothStudioError::HttpError` — never
    // as a silent fallback.

    /// Lists models the backend currently has loaded (`GET /v1/models`).
    pub async fn list_models(&self) -> Result<Vec<ModelInfo>, UnslothStudioError> {
        let url = format!("{}/v1/models", self.config.base_url);
        let mut builder = self.http_client.get(&url);
        if let Some(ref token) = self.config.api_token {
            builder = builder.bearer_auth(token).header("x-api-key", token);
        }

        let response = builder
            .send()
            .await
            .map_err(|e| UnslothStudioError::RequestError(format!("list models: {}", e)))?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(UnslothStudioError::HttpError {
                status: status.as_u16(),
                body,
                endpoint: format!("{}:/v1/models", self.config.backend),
            });
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| UnslothStudioError::ParseError(format!("list models: {}", e)))?;

        let data = json
            .get("data")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        serde_json::from_value(data)
            .map_err(|e| UnslothStudioError::ParseError(format!("list models data: {}", e)))
    }

    /// Loads a model into the backend's memory (`POST /v1/models/load`, pesti-server).
    pub async fn load_model(
        &self,
        model_path: &str,
        model_id: Option<&str>,
    ) -> Result<ModelLoadStatus, UnslothStudioError> {
        let url = format!("{}/v1/models/load", self.config.base_url);
        let body = ModelLoadRequest {
            model_path: model_path.to_string(),
            model_id: model_id.map(String::from),
        };

        let mut builder = self.http_client.post(&url).json(&body);
        if let Some(ref token) = self.config.api_token {
            builder = builder.bearer_auth(token).header("x-api-key", token);
        }

        let response = builder
            .send()
            .await
            .map_err(|e| UnslothStudioError::RequestError(format!("load model: {}", e)))?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(UnslothStudioError::HttpError {
                status: status.as_u16(),
                body,
                endpoint: format!("{}:/v1/models/load", self.config.backend),
            });
        }

        response
            .json::<ModelLoadStatus>()
            .await
            .map_err(|e| UnslothStudioError::ParseError(format!("load model: {}", e)))
    }

    /// Unloads a model from the backend (`POST /v1/models/unload`, pesti-server).
    pub async fn unload_model(&self, model: &str) -> Result<ModelUnloadStatus, UnslothStudioError> {
        let url = format!("{}/v1/models/unload", self.config.base_url);
        let body = serde_json::json!({ "model": model });

        let mut builder = self.http_client.post(&url).json(&body);
        if let Some(ref token) = self.config.api_token {
            builder = builder.bearer_auth(token).header("x-api-key", token);
        }

        let response = builder
            .send()
            .await
            .map_err(|e| UnslothStudioError::RequestError(format!("unload model: {}", e)))?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(UnslothStudioError::HttpError {
                status: status.as_u16(),
                body,
                endpoint: format!("{}:/v1/models/unload", self.config.backend),
            });
        }

        response
            .json::<ModelUnloadStatus>()
            .await
            .map_err(|e| UnslothStudioError::ParseError(format!("unload model: {}", e)))
    }

    /// Probes `GET /health` — reachability check for placement decisions.
    pub async fn health_check(&self) -> Result<serde_json::Value, UnslothStudioError> {
        let url = format!("{}/health", self.config.base_url);
        let response = self
            .http_client
            .get(&url)
            .send()
            .await
            .map_err(|e| UnslothStudioError::RequestError(format!("health check: {}", e)))?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(UnslothStudioError::HttpError {
                status: status.as_u16(),
                body,
                endpoint: format!("{}:/health", self.config.backend),
            });
        }

        response
            .json::<serde_json::Value>()
            .await
            .map_err(|e| UnslothStudioError::ParseError(format!("health check: {}", e)))
    }

    /// Sets the session store for persistence.
    pub fn with_session_store(mut self, store: SessionStore) -> Self {
        self.session_store = Some(store);
        self
    }

    /// Creates a new session and returns its ID.
    pub fn create_session(
        &mut self,
        system_prompt: Option<String>,
    ) -> Result<String, SessionError> {
        let session_id = match &self.session_store {
            Some(store) => store.create_session(system_prompt.clone())?,
            None => uuid::Uuid::new_v4().to_string(),
        };

        self.current_session_id = Some(session_id.clone());
        self.session = SessionState::with_system_prompt(
            system_prompt.unwrap_or_else(|| "You are a helpful assistant.".to_string()),
        );

        info!(
            "Created new session {} (endpoint: {})",
            session_id,
            self.config.endpoint.name()
        );

        Ok(session_id)
    }

    /// Loads an existing session from the store.
    pub fn load_session(&mut self, session_id: &str) -> Result<(), SessionError> {
        let state = match &self.session_store {
            Some(store) => store.get_session(session_id)?,
            None => SessionState::new(),
        };

        self.current_session_id = Some(session_id.to_string());
        self.session = state;

        info!(
            "Loaded session {} (endpoint: {})",
            session_id,
            self.config.endpoint.name()
        );
        Ok(())
    }

    /// Saves the current session state.
    pub fn save_session(&self) -> Result<(), SessionError> {
        if let (Some(store), Some(sid)) = (&self.session_store, &self.current_session_id) {
            store.update_session(sid, &self.session)?;
        }
        Ok(())
    }

    /// Sends a chat request and returns the unified response.
    ///
    /// The user input is wrapped in a `PromptEnvelope` with `SourceLabel::UserInput`
    /// and validated before being sent to the model. Returns `UnslothStudioError::PromptError`
    /// if the envelope fails validation (e.g., injection detected).
    pub async fn chat(
        &mut self,
        user_input: String,
    ) -> Result<UnifiedChatResponse, UnslothStudioError> {
        // Determine the previous response ID based on the endpoint.
        let previous_response_id = match self.config.endpoint {
            UnslothStudioEndpoint::Native => self.session.response_id.clone(),
            _ => None,
        };

        // Get the system prompt for this session (or use default).
        let system_prompt = self
            .session
            .message_history
            .iter()
            .find(|m| m.role == MessageRole::System)
            .map(|m| m.content.clone())
            .unwrap_or_else(|| "You are a helpful assistant.".to_string());

        // Build the prompt envelope with the user input.
        let session_id = self
            .current_session_id
            .clone()
            .unwrap_or_else(|| "no-session".to_string());
        let envelope = PromptEnvelope::from_raw(
            system_prompt,
            SourceLabel::SystemConfig,
            user_input,
            SourceLabel::UserInput,
            session_id,
            self.config.endpoint,
        );

        // Validate the envelope before sending.
        if let Err(e) = PromptValidator::validate(&envelope) {
            warn!("Prompt envelope validation failed: {}", e);
            return Err(UnslothStudioError::PromptError(e.to_string()));
        }

        // Build the unified request from the validated envelope.
        let req = UnifiedChatRequest::from_config(
            &self.config,
            envelope.user_content_str().to_string(),
            previous_response_id,
        );
        let mut req_with_system = req;
        req_with_system.system_prompt = Some(envelope.system_content().to_string());

        // Convert to endpoint-specific format and send.
        let response = match self.config.endpoint {
            UnslothStudioEndpoint::Native => self.send_native(&req_with_system).await,
            UnslothStudioEndpoint::Openai => self.send_openai(&req_with_system).await,
            UnslothStudioEndpoint::Anthropic => self.send_anthropic(&req_with_system).await,
            UnslothStudioEndpoint::MistralRsServe => self.send_openai(&req_with_system).await,
        }?;

        // Update session state with the response.
        self.session.update_with_response(&response);

        // Save session if using SQLite store.
        if let Err(e) = self.save_session() {
            warn!("Failed to save session: {}", e);
        }

        Ok(response)
    }

    /// Sends a chat request with a system prompt.
    ///
    /// The system prompt is wrapped with `SourceLabel::SystemInject` and
    /// validated. The user input is wrapped with `SourceLabel::UserInput`.
    /// Both are validated before being sent to the model.
    pub async fn chat_with_system(
        &mut self,
        system_prompt: String,
        user_input: String,
    ) -> Result<UnifiedChatResponse, UnslothStudioError> {
        let previous_response_id = match self.config.endpoint {
            UnslothStudioEndpoint::Native => self.session.response_id.clone(),
            _ => None,
        };

        // Build the prompt envelope with the provided system prompt.
        let session_id = self
            .current_session_id
            .clone()
            .unwrap_or_else(|| "no-session".to_string());
        let envelope = PromptEnvelope::from_raw(
            system_prompt,
            SourceLabel::SystemInject,
            user_input,
            SourceLabel::UserInput,
            session_id,
            self.config.endpoint,
        );

        // Validate the envelope before sending.
        if let Err(e) = PromptValidator::validate(&envelope) {
            warn!("Prompt envelope validation failed: {}", e);
            return Err(UnslothStudioError::PromptError(e.to_string()));
        }

        // Build the unified request from the validated envelope.
        let req = UnifiedChatRequest::from_config(
            &self.config,
            envelope.user_content_str().to_string(),
            previous_response_id,
        );
        let mut req_with_system = req;
        req_with_system.system_prompt = Some(envelope.system_content().to_string());

        let response = match self.config.endpoint {
            UnslothStudioEndpoint::Native => self.send_native(&req_with_system).await,
            UnslothStudioEndpoint::Openai => self.send_openai(&req_with_system).await,
            UnslothStudioEndpoint::Anthropic => self.send_anthropic(&req_with_system).await,
            UnslothStudioEndpoint::MistralRsServe => self.send_openai(&req_with_system).await,
        }?;

        self.session.update_with_response(&response);

        if let Err(e) = self.save_session() {
            warn!("Failed to save session: {}", e);
        }

        Ok(response)
    }

    /// Extracts tool calls from a response.
    pub fn extract_tool_calls(&self, response: &UnifiedChatResponse) -> Vec<ToolCallInfo> {
        response
            .output
            .iter()
            .filter_map(|item| match item {
                UnifiedOutputItem::ToolCall {
                    tool,
                    arguments,
                    output,
                    provider_info,
                } => Some(ToolCallInfo {
                    tool: tool.clone(),
                    arguments: arguments.clone(),
                    output: output.clone(),
                    provider_info: provider_info.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    /// Extracts text content from a response.
    pub fn extract_text(&self, response: &UnifiedChatResponse) -> String {
        response
            .output
            .iter()
            .filter_map(|item| match item {
                UnifiedOutputItem::Message { content } => Some(content.clone()),
                UnifiedOutputItem::Reasoning { content } => {
                    Some(format!("[reasoning] {}", content))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Sends a request to the native endpoint.
    async fn send_native(
        &self,
        req: &UnifiedChatRequest,
    ) -> Result<UnifiedChatResponse, UnslothStudioError> {
        let url = self.config.endpoint_url();
        let body = native::to_native_request(req);

        info!("Sending native request to {} (model: {})", url, req.model);

        let mut builder = self.http_client.post(&url);

        if let Some(ref token) = self.config.api_token {
            builder = builder.bearer_auth(token).header("x-api-key", token);
        }

        let response = builder
            .json(&body)
            .send()
            .await
            .map_err(|e| UnslothStudioError::RequestError(format!("Native endpoint: {}", e)))?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(UnslothStudioError::HttpError {
                status: status.as_u16(),
                body,
                endpoint: self.config.endpoint.name().to_string(),
            });
        }

        let json = response
            .json::<serde_json::Value>()
            .await
            .map_err(|e| UnslothStudioError::ParseError(format!("Native response: {}", e)))?;

        native::from_native_response(&json)
            .map_err(|e| UnslothStudioError::ParseError(e.to_string()))
    }

    /// Sends a request to the OpenAI-compatible endpoint.
    async fn send_openai(
        &self,
        req: &UnifiedChatRequest,
    ) -> Result<UnifiedChatResponse, UnslothStudioError> {
        let url = self.config.endpoint_url();
        let body = openai::to_openai_request(req);

        info!("Sending OpenAI request to {} (model: {})", url, req.model);

        let mut builder = self.http_client.post(&url);

        if let Some(ref token) = self.config.api_token {
            builder = builder.bearer_auth(token).header("x-api-key", token);
        }

        let response = builder
            .json(&body)
            .send()
            .await
            .map_err(|e| UnslothStudioError::RequestError(format!("OpenAI endpoint: {}", e)))?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(UnslothStudioError::HttpError {
                status: status.as_u16(),
                body,
                endpoint: self.config.endpoint.name().to_string(),
            });
        }

        let json = response
            .json::<serde_json::Value>()
            .await
            .map_err(|e| UnslothStudioError::ParseError(format!("OpenAI response: {}", e)))?;

        openai::from_openai_response(&json)
            .map_err(|e| UnslothStudioError::ParseError(e.to_string()))
    }

    /// Sends a request to the Anthropic-compatible endpoint.
    async fn send_anthropic(
        &self,
        req: &UnifiedChatRequest,
    ) -> Result<UnifiedChatResponse, UnslothStudioError> {
        let url = self.config.endpoint_url();
        let body = anthropic::to_anthropic_request(req);

        info!(
            "Sending Anthropic request to {} (model: {})",
            url, req.model
        );

        let mut builder = self.http_client.post(&url);

        if let Some(ref token) = self.config.api_token {
            builder = builder.bearer_auth(token).header("x-api-key", token);
        }

        let response =
            builder.json(&body).send().await.map_err(|e| {
                UnslothStudioError::RequestError(format!("Anthropic endpoint: {}", e))
            })?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(UnslothStudioError::HttpError {
                status: status.as_u16(),
                body,
                endpoint: self.config.endpoint.name().to_string(),
            });
        }

        let json = response
            .json::<serde_json::Value>()
            .await
            .map_err(|e| UnslothStudioError::ParseError(format!("Anthropic response: {}", e)))?;

        anthropic::from_anthropic_response(&json)
            .map_err(|e| UnslothStudioError::ParseError(e.to_string()))
    }
}
