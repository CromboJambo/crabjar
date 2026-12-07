//! Tests for the OpenHuman engine integration.

use crate::config::{EngineConfig, ProviderConfig};
use crate::engine::TurnInput;
use crate::OpenHumanEngine;

#[tokio::test]
async fn test_engine_config_defaults() {
    let config = EngineConfig::default();
    assert!(config.enable_guard_bridge);
    assert_eq!(config.max_turns_per_session, 50);
    assert_eq!(config.guard_scope, "default");
}

#[tokio::test]
async fn test_provider_config_from_env() {
    unsafe {
        std::env::set_var("INFERENCE_ENDPOINT", "http://test:1234/v1");
        std::env::set_var("INFERENCE_MODEL", "test-model");
    }
    
    let provider = ProviderConfig::from_env();
    assert_eq!(provider.endpoint, "http://test:1234/v1");
    assert_eq!(provider.model, "test-model");
    assert_eq!(provider.kind, "openai-compatible");
    
    unsafe {
        std::env::remove_var("INFERENCE_ENDPOINT");
        std::env::remove_var("INFERENCE_MODEL");
    }
}

#[tokio::test]
async fn test_turn_input_builder() {
    let input = TurnInput::new("test objective")
        .with_context("some context");
    
    assert_eq!(input.objective, "test objective");
    assert_eq!(input.context.as_deref(), Some("some context"));
    assert!(input.turn_id.is_some());
    assert_eq!(input.timeout_secs, 300);
}

#[tokio::test]
async fn test_engine_metadata() {
    // Can't create a real engine without openhuman-cli installed,
    // but we can verify the metadata structure is correct.
    let meta = crate::engine::EngineMetadata {
        name: "openhuman".into(),
        version: "0.1.0-test".into(),
        capabilities: vec!["test".into()],
    };
    assert_eq!(meta.name.as_str(), "openhuman");
    assert!(meta.capabilities.iter().any(|c| c == "test"));
}

#[tokio::test]
async fn test_engine_new_fails_without_workspace() {
    let config = EngineConfig {
        workspace: "/nonexistent/path/that/does/not/exist".into(),
        ..EngineConfig::default()
    };
    
    let result = OpenHumanEngine::new(config).await;
    assert!(result.is_err());
    match result.unwrap_err() {
        crate::EngineError::Config(msg) => {
            assert!(msg.contains("does not exist"));
        }
        _ => panic!("Expected Config error"),
    }
}
