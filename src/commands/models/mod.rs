//! Model discovery across inference endpoints (`crabjar models`).
//!
//! Probes OpenAI-compatible `/v1/models` endpoints and reports which models
//! are available, with per-endpoint status classification. Endpoints come
//! from a user-level TOML config (default `~/.config/crabjar/models.toml`)
//! plus repeatable `--endpoint` flags. API keys are referenced by env var
//! name (`api_key_env`) and resolved at probe time — never stored in config.
//!
//! Auth headers follow the orchestrator's Strata parity pattern:
//! `bearer_auth` + `x-api-key` sent together (see lm_studio_client/client.rs).

mod config;
mod probe;
mod types;

pub use config::{load_config_endpoints, merge_endpoints};
pub use probe::{build_client, probe_all};
pub use types::{EndpointConfig, ModelEntry, ProbeResult, ProbeStatus};

use crabjar_lib::{ModelsArgs, ModelsCommand};

/// `crabjar models list` — structured JSON per the CLI output contract.
pub async fn handle_list(args: &ModelsArgs) -> Result<serde_json::Value, String> {
    let (config_eps, note) = load_config_endpoints(args.config.as_deref());
    let endpoints = merge_endpoints(config_eps, &args.endpoint);

    let mut payload = serde_json::json!({ "endpoints": [] });
    if !endpoints.is_empty() {
        let client = build_client(args.timeout_secs)?;
        let results = probe_all(&endpoints, &client).await;
        let up = results
            .iter()
            .filter(|r| matches!(r.status, ProbeStatus::Up { .. }))
            .count();
        let auth_failed = results
            .iter()
            .filter(|r| matches!(r.status, ProbeStatus::AuthFailed))
            .count();
        let down = results.len() - up - auth_failed;
        let model_count: usize = results.iter().map(|r| r.models.len()).sum();
        payload = serde_json::json!({
            "endpoints": results,
            "summary": {
                "total": results.len(),
                "up": up,
                "auth_failed": auth_failed,
                "down": down,
                "models": model_count,
            },
        });
    }

    let hint = if endpoints.is_empty() {
        Some("no endpoints configured; create ~/.config/crabjar/models.toml with [[endpoint]] tables or pass --endpoint <url>".to_string())
    } else {
        None
    };

    let mut out = serde_json::json!({
        "success": true,
        "payload": payload,
        "doubt": {
            "assumptions": [
                "endpoints speak OpenAI-compatible /v1/models semantics",
                "API keys resolve from process env via api_key_env names; secrets never live in config",
            ],
            "blind_spots": [
                "loaded/quant/context_length are Unsloth Studio extensions; other servers omit them",
                "a probe is one instant in time — models load and unload between refreshes",
            ],
            "last_validation": format!("probed at {}", chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%:z")),
            "stale_after": "any model load/unload or server restart",
        },
    });
    if let Some(note) = note.filter(|n| n.starts_with("failed to parse")) {
        out["config_error"] = serde_json::Value::String(note);
    }
    if let Some(h) = hint {
        out["hint"] = serde_json::Value::String(h);
    }
    Ok(out)
}

/// `crabjar models tui` — interactive browser for herdr panes.
pub async fn handle_tui(args: &ModelsArgs) -> Result<serde_json::Value, String> {
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() {
        return Err(
            "models tui requires an interactive terminal; use 'crabjar models list' for JSON output"
                .into(),
        );
    }
    let (config_eps, _note) = load_config_endpoints(args.config.as_deref());
    let endpoints = merge_endpoints(config_eps, &args.endpoint);
    if endpoints.is_empty() {
        return Err("no endpoints configured; create ~/.config/crabjar/models.toml or pass --endpoint <url>".into());
    }
    let client = build_client(args.timeout_secs)?;
    super::models_tui::run(endpoints, client).await?;
    Ok(serde_json::json!({ "success": true, "message": "tui exited" }))
}

/// Dispatch entry point wired from main.rs.
pub async fn handle(command: ModelsCommand) -> Result<serde_json::Value, String> {
    match command {
        ModelsCommand::List(args) => handle_list(&args).await,
        ModelsCommand::Tui(args) => handle_tui(&args).await,
    }
}
