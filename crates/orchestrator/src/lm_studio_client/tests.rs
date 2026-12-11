//! Tests for lm_studio_client submodules.

use super::session::{SessionState, SessionStore};
use super::*;
use serial_test::serial;

#[test]
fn endpoint_native_path() {
    let ep = UnslothStudioEndpoint::Native;
    assert_eq!(ep.path(), "/api/v1/chat");
}

#[test]
fn endpoint_openai_path() {
    let ep = UnslothStudioEndpoint::Openai;
    assert_eq!(ep.path(), "/v1/chat/completions");
}

#[test]
fn endpoint_anthropic_path() {
    let ep = UnslothStudioEndpoint::Anthropic;
    assert_eq!(ep.path(), "/v1/messages");
}

#[test]
fn endpoint_native_name() {
    let ep = UnslothStudioEndpoint::Native;
    assert_eq!(ep.name(), "native");
}

#[test]
fn endpoint_openai_name() {
    let ep = UnslothStudioEndpoint::Openai;
    assert_eq!(ep.name(), "openai-compat");
}

#[test]
fn endpoint_anthropic_name() {
    let ep = UnslothStudioEndpoint::Anthropic;
    assert_eq!(ep.name(), "anthropic-compat");
}

#[test]
#[serial]
fn endpoint_from_env_default() {
    unsafe {
        std::env::remove_var("LM_STUDIO_ENDPOINT");
    }
    let ep = UnslothStudioEndpoint::from_env();
    assert_eq!(ep, UnslothStudioEndpoint::Openai);
}

#[test]
#[serial]
fn endpoint_from_env_native() {
    unsafe {
        std::env::set_var("LM_STUDIO_ENDPOINT", "native");
    }
    let ep = UnslothStudioEndpoint::from_env();
    assert_eq!(ep, UnslothStudioEndpoint::Native);
    unsafe {
        std::env::remove_var("LM_STUDIO_ENDPOINT");
    }
}

#[test]
#[serial]
fn endpoint_from_env_openai() {
    unsafe {
        std::env::set_var("LM_STUDIO_ENDPOINT", "openai");
    }
    let ep = UnslothStudioEndpoint::from_env();
    assert_eq!(ep, UnslothStudioEndpoint::Openai);
    unsafe {
        std::env::remove_var("LM_STUDIO_ENDPOINT");
    }
}

#[test]
#[serial]
fn endpoint_from_env_anthropic() {
    unsafe {
        std::env::set_var("LM_STUDIO_ENDPOINT", "anthropic");
    }
    let ep = UnslothStudioEndpoint::from_env();
    assert_eq!(ep, UnslothStudioEndpoint::Anthropic);
    unsafe {
        std::env::remove_var("LM_STUDIO_ENDPOINT");
    }
}

#[test]
#[serial]
fn endpoint_from_env_invalid_defaults_to_openai() {
    unsafe {
        std::env::set_var("LM_STUDIO_ENDPOINT", "invalid");
    }
    let ep = UnslothStudioEndpoint::from_env();
    assert_eq!(ep, UnslothStudioEndpoint::Openai);
    unsafe {
        std::env::remove_var("LM_STUDIO_ENDPOINT");
    }
}

#[test]
#[serial]
fn config_from_env_defaults() {
    clear_backend_env();
    unsafe {
        std::env::remove_var("LM_STUDIO_MODEL");
        std::env::remove_var("LM_STUDIO_CONTEXT_LENGTH");
        std::env::remove_var("LM_STUDIO_TEMPERATURE");
        std::env::remove_var("LM_STUDIO_MAX_OUTPUT_TOKENS");
        std::env::remove_var("LM_API_TOKEN");
    }

    let config = UnslothStudioConfig::from_env();
    // No env vars set → documented defaults (the old ":1234" expectation was
    // leftover-state rot; nothing in the suite sets that URL anymore).
    assert_eq!(config.base_url, "http://127.0.0.1:8081");
    assert_eq!(config.default_model, "local-model");
    assert!(config.api_token.is_none());
    assert!(config.default_context_length.is_none());
    assert!(config.default_temperature.is_none());
    assert!(config.default_max_output_tokens.is_none());
}

#[test]
fn config_endpoint_url_constructed() {
    let config = UnslothStudioConfig {
        base_url: "http://localhost:1234".to_string(),
        serve_base_url: None,
        endpoint: UnslothStudioEndpoint::Openai,
        api_token: None,
        default_model: "test-model".to_string(),
        default_context_length: None,
        default_temperature: None,
        default_max_output_tokens: None,
        backend: BackendKind::UnslothStudio,
    };
    assert_eq!(
        config.endpoint_url(),
        "http://localhost:1234/v1/chat/completions"
    );
}

#[test]
fn config_endpoint_url_native() {
    let config = UnslothStudioConfig {
        base_url: "http://example.com:8080".to_string(),
        serve_base_url: None,
        endpoint: UnslothStudioEndpoint::Native,
        api_token: None,
        default_model: "test".to_string(),
        default_context_length: None,
        default_temperature: None,
        default_max_output_tokens: None,
        backend: BackendKind::UnslothStudio,
    };
    assert_eq!(config.endpoint_url(), "http://example.com:8080/api/v1/chat");
}

#[test]
fn config_endpoint_url_anthropic() {
    let config = UnslothStudioConfig {
        base_url: "http://example.com:8080".to_string(),
        serve_base_url: None,
        endpoint: UnslothStudioEndpoint::Anthropic,
        api_token: None,
        default_model: "test".to_string(),
        default_context_length: None,
        default_temperature: None,
        default_max_output_tokens: None,
        backend: BackendKind::UnslothStudio,
    };
    assert_eq!(config.endpoint_url(), "http://example.com:8080/v1/messages");
}

#[test]
fn message_role_serde_user() {
    let role = MessageRole::User;
    let json = serde_json::to_string(&role).unwrap();
    assert_eq!(json, "\"user\"");
}

#[test]
fn message_role_serde_system() {
    let role = MessageRole::System;
    let json = serde_json::to_string(&role).unwrap();
    assert_eq!(json, "\"system\"");
}

#[test]
fn message_role_serde_assistant() {
    let role = MessageRole::Assistant;
    let json = serde_json::to_string(&role).unwrap();
    assert_eq!(json, "\"assistant\"");
}

#[test]
fn message_role_serde_roundtrip_user() {
    let role = MessageRole::User;
    let json = serde_json::to_string(&role).unwrap();
    let restored: MessageRole = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, role);
}

#[test]
fn unified_message_clone_works() {
    let msg = UnifiedMessage {
        role: MessageRole::User,
        content: "hello".to_string(),
    };
    let cloned = msg.clone();
    assert_eq!(cloned.role, msg.role);
    assert_eq!(cloned.content, msg.content);
}

#[test]
fn unified_chat_request_from_config() {
    let config = UnslothStudioConfig {
        base_url: "http://localhost:1234".to_string(),
        serve_base_url: None,
        endpoint: UnslothStudioEndpoint::Openai,
        api_token: Some("token".to_string()),
        default_model: "test-model".to_string(),
        default_context_length: Some(4096),
        default_temperature: Some(0.7),
        default_max_output_tokens: Some(1024),
        backend: BackendKind::UnslothStudio,
    };
    let req = UnifiedChatRequest::from_config(&config, "hello".to_string(), None);
    assert_eq!(req.model, "test-model");
    assert_eq!(req.input.content, "hello");
    assert_eq!(req.temperature, Some(0.7));
    assert_eq!(req.max_output_tokens, Some(1024));
    assert_eq!(req.context_length, Some(4096));
}

#[test]
fn unified_chat_request_from_config_with_prev_id() {
    let config = UnslothStudioConfig {
        base_url: "http://localhost:1234".to_string(),
        serve_base_url: None,
        endpoint: UnslothStudioEndpoint::Native,
        api_token: None,
        default_model: "test-model".to_string(),
        default_context_length: None,
        default_temperature: None,
        default_max_output_tokens: None,
        backend: BackendKind::UnslothStudio,
    };
    let prev_id = Some("resp-123".to_string());
    let req = UnifiedChatRequest::from_config(&config, "world".to_string(), prev_id.clone());
    assert_eq!(req.previous_response_id, prev_id);
}

#[test]
fn session_state_new() {
    let state = SessionState::new();
    assert!(state.response_id.is_none());
    assert!(state.message_history.is_empty());
}

#[test]
fn session_state_with_system_prompt() {
    let state = SessionState::with_system_prompt("You are helpful".to_string());
    assert!(state.response_id.is_none());
    assert_eq!(state.message_history.len(), 1);
    assert_eq!(state.message_history[0].role, MessageRole::System);
    assert_eq!(state.message_history[0].content, "You are helpful");
}

#[test]
fn session_state_update_with_response() {
    let mut state = SessionState::new();
    let response = UnifiedChatResponse {
        model_instance_id: "model-1".to_string(),
        output: vec![UnifiedOutputItem::Message {
            content: "Hello!".to_string(),
        }],
        stats: None,
        response_id: Some("resp-456".to_string()),
    };
    state.update_with_response(&response);
    assert_eq!(state.response_id, Some("resp-456".to_string()));
    assert_eq!(state.message_history.len(), 1);
    assert_eq!(state.message_history[0].role, MessageRole::Assistant);
    assert_eq!(state.message_history[0].content, "Hello!");
}

#[test]
fn session_state_add_user_message() {
    let mut state = SessionState::new();
    state.add_user_message("How are you?".to_string());
    assert_eq!(state.message_history.len(), 1);
    assert_eq!(state.message_history[0].role, MessageRole::User);
    assert_eq!(state.message_history[0].content, "How are you?");
}

#[test]
fn session_state_has_response_id() {
    let mut state = SessionState::new();
    assert!(!state.has_response_id());
    state.response_id = Some("resp-789".to_string());
    assert!(state.has_response_id());
}

#[test]
fn session_store_new() {
    let store = SessionStore::new("/tmp/test-sessions.db".to_string());
    assert_eq!(store.db_path, "/tmp/test-sessions.db");
}

#[test]
fn session_store_create_and_get() {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let store = SessionStore::new(format!("/tmp/test-sessions-get-{}.db", ts));
    let session_id = store
        .create_session(Some("Test system".to_string()))
        .unwrap();
    let state = store.get_session(&session_id).unwrap();
    assert_eq!(state.response_id, None);
    assert!(state.message_history.is_empty());
}

#[test]
fn session_store_delete() {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let store = SessionStore::new(format!("/tmp/test-sessions-del-{}.db", ts));
    let session_id = store.create_session(None).unwrap();
    store.delete_session(&session_id).unwrap();
    // Delete is idempotent
    assert!(store.delete_session(&session_id).is_ok());
}

#[test]
fn unified_stats_default() {
    let stats = UnifiedStats {
        input_tokens: 10,
        total_output_tokens: 20,
        reasoning_output_tokens: None,
        tokens_per_second: Some(5.0),
        time_to_first_token_seconds: Some(0.1),
        model_load_time_seconds: Some(2.0),
    };
    assert_eq!(stats.input_tokens, 10);
    assert_eq!(stats.total_output_tokens, 20);
    assert_eq!(stats.tokens_per_second, Some(5.0));
}

#[test]
fn parse_openai_usage_maps_strata_payload() {
    // Measured Strata response shape (2026-12-11): wire names differ from
    // UnifiedStats; direct deserialization used to fail silently here.
    let v = serde_json::json!({
        "prompt_tokens": 29,
        "completion_tokens": 16,
        "total_tokens": 45,
        "prompt_tokens_details": {"cached_tokens": 0},
        "completion_tokens_details": {"reasoning_tokens": 16}
    });
    let s = super::endpoints::openai::parse_openai_usage(&v).expect("usage should map");
    assert_eq!(s.input_tokens, 29);
    assert_eq!(s.total_output_tokens, 16);
    assert_eq!(s.reasoning_output_tokens, Some(16));
}

#[test]
fn parse_openai_usage_missing_fields_returns_none() {
    let v = serde_json::json!({"total_tokens": 5});
    assert!(super::endpoints::openai::parse_openai_usage(&v).is_none());
}

#[test]
fn parse_anthropic_usage_maps_payload() {
    let v = serde_json::json!({"input_tokens": 12, "output_tokens": 34});
    let s = super::endpoints::anthropic::parse_anthropic_usage(&v).expect("usage should map");
    assert_eq!(s.input_tokens, 12);
    assert_eq!(s.total_output_tokens, 34);
}

#[test]
fn tool_provider_info_new() {
    let info = ToolProviderInfo {
        provider_type: "mcp".to_string(),
        plugin_id: Some("plugin-1".to_string()),
        server_label: Some("label".to_string()),
    };
    assert_eq!(info.provider_type, "mcp");
    assert_eq!(info.plugin_id, Some("plugin-1".to_string()));
    assert_eq!(info.server_label, Some("label".to_string()));
}

#[test]
fn tool_call_info_new() {
    let info = ToolCallInfo {
        tool: "get_weather".to_string(),
        arguments: serde_json::json!({"city": "SF"}),
        output: Some("sunny".to_string()),
        provider_info: Some(ToolProviderInfo {
            provider_type: "mcp".to_string(),
            plugin_id: None,
            server_label: None,
        }),
    };
    assert_eq!(info.tool, "get_weather");
    assert_eq!(info.output, Some("sunny".to_string()));
}

#[test]
fn unified_output_item_message() {
    let item = UnifiedOutputItem::Message {
        content: "Hello".to_string(),
    };
    assert!(matches!(item, UnifiedOutputItem::Message { .. }));
}

#[test]
fn unified_output_item_tool_call() {
    let item = UnifiedOutputItem::ToolCall {
        tool: "cmd".to_string(),
        arguments: serde_json::json!({"arg": "val"}),
        output: None,
        provider_info: None,
    };
    assert!(matches!(item, UnifiedOutputItem::ToolCall { .. }));
}

#[test]
fn unified_output_item_reasoning() {
    let item = UnifiedOutputItem::Reasoning {
        content: "Let me think...".to_string(),
    };
    assert!(matches!(item, UnifiedOutputItem::Reasoning { .. }));
}

#[test]
fn unified_output_item_invalid_tool_call() {
    let item = UnifiedOutputItem::InvalidToolCall {
        reason: "missing arg".to_string(),
        metadata: Some(serde_json::json!({"expected": "arg"})),
        tool_name: Some("cmd".to_string()),
        provider_info: None,
    };
    assert!(matches!(item, UnifiedOutputItem::InvalidToolCall { .. }));
}

#[test]
fn reasoning_level_serde() {
    let level = ReasoningLevel::High;
    let json = serde_json::to_string(&level).unwrap();
    assert_eq!(json, "\"high\"");
    let restored: ReasoningLevel = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, ReasoningLevel::High);
}

#[test]
fn endpoint_mistralrs_path() {
    let ep = UnslothStudioEndpoint::MistralRsServe;
    assert_eq!(ep.path(), "/v1/chat/completions");
    assert_eq!(ep.name(), "mistralrs-serve");
}

#[test]
#[serial]
fn endpoint_mistralrs_from_env() {
    unsafe {
        // UNSLOTH_STUDIO_ENDPOINT takes precedence — clear it so the legacy
        // LM_STUDIO_ENDPOINT var this test exercises actually applies.
        std::env::remove_var("UNSLOTH_STUDIO_ENDPOINT");
        std::env::set_var("LM_STUDIO_ENDPOINT", "mistralrs");
    }
    let ep = UnslothStudioEndpoint::from_env();
    assert_eq!(ep, UnslothStudioEndpoint::MistralRsServe);
    unsafe {
        std::env::remove_var("LM_STUDIO_ENDPOINT");
    }
}

#[test]
fn config_endpoint_url_mistralrs_default() {
    let config = UnslothStudioConfig {
        base_url: "http://localhost:1234".to_string(),
        serve_base_url: None,
        endpoint: UnslothStudioEndpoint::MistralRsServe,
        api_token: None,
        default_model: "test".to_string(),
        default_context_length: None,
        default_temperature: None,
        default_max_output_tokens: None,
        backend: BackendKind::UnslothStudio,
    };
    // Should use base_url when serve_base_url is None
    assert_eq!(
        config.endpoint_url(),
        "http://localhost:1234/v1/chat/completions"
    );
}

#[test]
fn config_endpoint_url_mistralrs_with_serve() {
    let config = UnslothStudioConfig {
        base_url: "http://localhost:1234".to_string(),
        serve_base_url: Some("http://localhost:8081".to_string()),
        endpoint: UnslothStudioEndpoint::MistralRsServe,
        api_token: None,
        default_model: "test".to_string(),
        default_context_length: None,
        default_temperature: None,
        default_max_output_tokens: None,
        backend: BackendKind::UnslothStudio,
    };
    assert_eq!(
        config.endpoint_url(),
        "http://localhost:8081/v1/chat/completions"
    );
}

#[test]
#[serial]
fn config_from_env_with_all_vars() {
    clear_backend_env();
    unsafe {
        std::env::set_var("LM_STUDIO_URL", "http://custom:9999");
        std::env::set_var("LM_STUDIO_MODEL", "my-model");
        std::env::set_var("LM_STUDIO_CONTEXT_LENGTH", "8192");
        std::env::set_var("LM_STUDIO_TEMPERATURE", "0.9");
        std::env::set_var("LM_STUDIO_MAX_OUTPUT_TOKENS", "2048");
        std::env::set_var("LM_API_TOKEN", "secret");
        std::env::set_var("MISTRALRS_SERVE_URL", "http://serve:8081");
    }

    let config = UnslothStudioConfig::from_env();
    assert_eq!(config.base_url, "http://custom:9999");
    assert_eq!(config.default_model, "my-model");
    assert_eq!(config.default_context_length, Some(8192));
    assert_eq!(config.default_temperature, Some(0.9));
    assert_eq!(config.default_max_output_tokens, Some(2048));
    assert_eq!(config.api_token, Some("secret".to_string()));
    assert_eq!(config.serve_base_url, Some("http://serve:8081".to_string()));

    unsafe {
        std::env::remove_var("LM_STUDIO_URL");
        std::env::remove_var("LM_STUDIO_MODEL");
        std::env::remove_var("LM_STUDIO_CONTEXT_LENGTH");
        std::env::remove_var("LM_STUDIO_TEMPERATURE");
        std::env::remove_var("LM_STUDIO_MAX_OUTPUT_TOKENS");
        std::env::remove_var("LM_API_TOKEN");
        std::env::remove_var("MISTRALRS_SERVE_URL");
    }
}

// ---------------------------------------------------------------------------
// I1 pesti backend seam
// ---------------------------------------------------------------------------

fn clear_backend_env() {
    unsafe {
        std::env::remove_var("PESTI_SERVER_URL");
        std::env::remove_var("CRABJAR_INFERENCE_BACKEND");
        std::env::remove_var("UNSLOTH_STUDIO_URL");
        std::env::remove_var("LM_STUDIO_URL");
        std::env::remove_var("UNSLOTH_STUDIO_ENDPOINT");
        std::env::remove_var("LM_STUDIO_ENDPOINT");
    }
}

#[test]
#[serial]
fn config_from_env_pesti_url() {
    clear_backend_env();
    unsafe {
        std::env::set_var("PESTI_SERVER_URL", "http://ftw3:8085");
    }
    let config = UnslothStudioConfig::from_env();
    assert_eq!(config.backend, BackendKind::Pesti);
    assert_eq!(config.base_url, "http://ftw3:8085");
    // pesti only speaks the OpenAI-compatible protocol
    assert_eq!(config.endpoint, UnslothStudioEndpoint::Openai);
    assert_eq!(
        config.endpoint_url(),
        "http://ftw3:8085/v1/chat/completions"
    );
    clear_backend_env();
}

#[test]
#[serial]
fn config_from_env_pesti_flag_default_url() {
    clear_backend_env();
    unsafe {
        std::env::set_var("CRABJAR_INFERENCE_BACKEND", "pesti");
    }
    let config = UnslothStudioConfig::from_env();
    assert_eq!(config.backend, BackendKind::Pesti);
    assert_eq!(config.base_url, DEFAULT_PESTI_URL);
    clear_backend_env();
}

#[test]
#[serial]
fn config_from_env_pesti_forces_openai_endpoint() {
    clear_backend_env();
    unsafe {
        std::env::set_var("PESTI_SERVER_URL", "http://ftw3:8085");
        std::env::set_var("UNSLOTH_STUDIO_ENDPOINT", "native");
    }
    let config = UnslothStudioConfig::from_env();
    assert_eq!(config.endpoint, UnslothStudioEndpoint::Openai);
    clear_backend_env();
}

#[test]
#[serial]
fn config_from_env_default_is_unsloth() {
    clear_backend_env();
    let config = UnslothStudioConfig::from_env();
    assert_eq!(config.backend, BackendKind::UnslothStudio);
    assert_eq!(config.base_url, "http://127.0.0.1:8081");
}

#[test]
fn backend_kind_display() {
    assert_eq!(BackendKind::Pesti.to_string(), "pesti");
    assert_eq!(BackendKind::UnslothStudio.to_string(), "unsloth-studio");
}

#[test]
fn model_info_parses_pesti_list_shape() {
    // Exact shape pesti-server's GET /v1/models returns.
    let body = serde_json::json!({
        "object": "list",
        "data": [
            {"id": "Qwen3.8-27B-Q4_K_M.gguf", "object": "model", "created": 1733875200, "owned_by": "pesti"}
        ]
    });
    let data = body.get("data").cloned().unwrap();
    let models: Vec<ModelInfo> = serde_json::from_value(data).unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "Qwen3.8-27B-Q4_K_M.gguf");
    assert_eq!(models[0].owned_by.as_deref(), Some("pesti"));
}

/// Spawns a TCP server that serves `response` once per connection (up to `times`).
fn spawn_mock_server(response: String, times: usize) -> String {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let addr = listener.local_addr().expect("local addr");
    std::thread::spawn(move || {
        for _ in 0..times {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf); // best-effort drain of the request
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        }
    });
    format!("http://{}", addr)
}

fn http_response(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        status,
        body.len(),
        body
    )
}

#[tokio::test]
#[serial]
async fn list_models_parses_mock_server() {
    clear_backend_env();
    let body = r#"{"object":"list","data":[{"id":"m1.gguf","object":"model","created":1,"owned_by":"pesti"}]}"#;
    let base = spawn_mock_server(http_response("200 OK", body), 1);
    unsafe {
        std::env::set_var("PESTI_SERVER_URL", &base);
    }
    let client = UnslothStudioClient::from_env();
    let models = client.list_models().await.expect("list_models ok");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "m1.gguf");
    clear_backend_env();
}

#[tokio::test]
#[serial]
async fn model_not_loaded_produces_typed_http_error() {
    // AC3: pesti's "model not loaded" response must surface as a typed error,
    // never as a silent fallback or panic.
    clear_backend_env();
    let body = r#"{"error":"model not loaded"}"#;
    let base = spawn_mock_server(http_response("404 Not Found", body), 1);
    unsafe {
        std::env::set_var("PESTI_SERVER_URL", &base);
    }
    let client = UnslothStudioClient::from_env();
    let err = client
        .unload_model("missing.gguf")
        .await
        .expect_err("unloaded model must error");
    match err {
        UnslothStudioError::HttpError {
            status,
            body: b,
            endpoint,
        } => {
            assert_eq!(status, 404);
            assert!(b.contains("model not loaded"), "body preserved: {}", b);
            assert!(
                endpoint.contains("/v1/models/unload"),
                "endpoint: {}",
                endpoint
            );
        }
        other => panic!("expected HttpError, got {:?}", other),
    }
    clear_backend_env();
}

#[tokio::test]
#[serial]
async fn unreachable_backend_produces_typed_error() {
    // AC3: connection failure must be a typed RequestError, not a hang or fallback.
    clear_backend_env();
    unsafe {
        std::env::set_var("PESTI_SERVER_URL", "http://127.0.0.1:1");
    }
    let client = UnslothStudioClient::from_env();
    let err = client
        .list_models()
        .await
        .expect_err("unreachable backend must error");
    assert!(
        matches!(err, UnslothStudioError::RequestError(_)),
        "expected RequestError, got {:?}",
        err
    );
    clear_backend_env();
}
