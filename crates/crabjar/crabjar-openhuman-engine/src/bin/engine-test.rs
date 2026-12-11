use anyhow::Result;
use clap::Parser;
use crabjar_openhuman_engine::{
    AgentEngine, EngineConfig, OpenHumanEngine, ProviderConfig, TurnInput,
};

#[derive(Parser, Debug)]
#[command(name = "engine-test", about = "Test the OpenHuman engine integration")]
struct Args {
    /// The objective/prompt to send to the agent
    #[arg(default_value = "Say hello in one word")]
    objective: String,

    /// Path to openhuman-core binary
    #[arg(long, env = "OPENHUMAN_CLI_PATH")]
    cli_path: Option<String>,

    /// Model to use
    #[arg(long, default_value = "qwen2.5-coder-1.5b-instruct")]
    model: String,

    /// Provider endpoint URL
    #[arg(long, default_value = "http://localhost:8081/v1")]
    provider_endpoint: String,

    /// Timeout in seconds
    #[arg(long, default_value_t = 120)]
    timeout_secs: u64,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter("crabjar_openhuman_engine=debug")
        .init();

    let args = Args::parse();

    // Build config matching the actual EngineConfig struct
    let mut config = EngineConfig::default();
    config.workspace = "/tmp/openhuman-test".to_string();
    config.provider = ProviderConfig {
        kind: "openai-compatible".to_string(),
        endpoint: args.provider_endpoint.clone(),
        model: args.model.clone(),
        api_key: Some("test-key".to_string()),
    };
    config.enable_guard_bridge = false; // Disable guard for testing
    if let Some(path) = &args.cli_path {
        config.cli_path = Some(path.clone());
    }

    // Create workspace if it doesn't exist
    std::fs::create_dir_all(&config.workspace)?;

    println!("=== Testing OpenHuman Engine Integration ===");
    println!("Model: {}", args.model);
    println!("Endpoint: {}", args.provider_endpoint);
    println!("Objective: {}", args.objective);
    println!();

    // Create engine (async)
    let engine = match OpenHumanEngine::new(config).await {
        Ok(e) => e,
        Err(e) => {
            eprintln!("Failed to create engine: {e}");
            std::process::exit(1);
        }
    };

    println!("Engine created successfully.");
    println!();

    // Run a turn
    let input =
        TurnInput::new(&args.objective).with_context("This is an integration test from CrabJar.");

    match engine.run_turn(input).await {
        Ok(result) => {
            println!("=== SUCCESS ===");
            println!("Turn ID: {}", result.turn_id);
            println!("Duration: {}ms", result.duration_ms);
            println!(
                "Response (first 500 chars): {}",
                &result.response[..result.response.len().min(500)]
            );
        }
        Err(e) => {
            eprintln!("=== ERROR ===");
            eprintln!("{e}");
            std::process::exit(1);
        }
    }

    Ok(())
}
