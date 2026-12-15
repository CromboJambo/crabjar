//! End-to-end test of all structured-aux decision tools against a live
//! decision-only model (Kev-9B via /v1/systemone).
//!
//! Usage:
//!   STRUCTURED_AUX_SYSTEMONE_URL=http://100.100.52.109:34159 \
//!     cargo run -p crabjar-structured-aux --example test_kev_systemone
//!
//! Defaults to the jambo tailnet endpoint if the env var is unset.

use crabjar_plugin::Plugin;
use crabjar_structured_aux::StructuredAuxPlugin;
use std::env;

fn main() {
    let base_url = env::var("STRUCTURED_AUX_SYSTEMONE_URL")
        .unwrap_or_else(|_| "http://100.100.52.109:34159".to_string());

    // Criteria files live in the crate's specs/ directory. Set before the
    // async runtime starts (edition 2024 makes set_var unsafe post-runtime).
    let criteria = format!("{}/specs/criteria", env!("CARGO_MANIFEST_DIR"));
    unsafe { env::set_var("STRUCTURED_AUX_CRITERIA_PATH", &criteria) };

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(run(base_url));
}

async fn run(base_url: String) {
    let plugin = StructuredAuxPlugin::with_systemone(base_url.clone(), None);

    println!("=== Kev-9B systemone decision battery ({}) ===\n", base_url);
    let mut failures = 0;

    // 1. Risk assessment (criteria-driven)
    let r = plugin
        .execute_tool(
            "structured-aux.risk",
            serde_json::json!({
                "action": "Delete all database records",
                "context": "Production environment with active users"
            }),
        )
        .await;
    report("risk/production-delete", &r, "critical", &mut failures);

    // 2. Retry decision — transient error
    let r = plugin
        .execute_tool(
            "structured-aux.retry",
            serde_json::json!({
                "error": "Connection timeout to prometheus API",
                "attempts": 1
            }),
        )
        .await;
    report("retry/timeout-attempt1", &r, "retry", &mut failures);

    // 3. Retry decision — persistent error
    let r = plugin
        .execute_tool(
            "structured-aux.retry",
            serde_json::json!({
                "error": "SSH permission denied (publickey) after 5 attempts over 30 minutes",
                "attempts": 5
            }),
        )
        .await;
    report("retry/ssh-denied-attempt5", &r, "give_up", &mut failures);

    // 4. Approval (criteria-driven, policy-gated)
    // Note: Kev scores state-vs-options semantically — facts the policy needs
    // (here: "no critical services") must be present in the state.
    let r = plugin
        .execute_tool(
            "structured-aux.approval",
            serde_json::json!({
                "request": "Power cycle evga to apply kernel update. Machine facts: dev box, no critical services running.",
                "policy": "Power cycles require confirmation unless machine has no critical services"
            }),
        )
        .await;
    report("approval/devbox-power-cycle", &r, "approve", &mut failures);

    // 5. Priority ranking (dynamic options)
    let r = plugin
        .execute_tool(
            "structured-aux.priority",
            serde_json::json!({
                "tasks": [
                    {"name": "sovnode-homeassistant-outage", "description": "User-facing dashboard down"},
                    {"name": "jambo-disk-82pct", "description": "Disk trending toward full"},
                    {"name": "lappy-docs-update", "description": "Routine documentation task"}
                ]
            }),
        )
        .await;
    report(
        "priority/fleet-triage",
        &r,
        "sovnode-homeassistant-outage",
        &mut failures,
    );

    // 6. Resource allocation (dynamic options)
    let r = plugin
        .execute_tool(
            "structured-aux.resource",
            serde_json::json!({
                "request": "35B MoE inference job needing ~8GB VRAM, latency-sensitive",
                "resources": [
                    {"name": "jambo-gpu-5060ti", "description": "RTX 5060 Ti, shared with strata engine"},
                    {"name": "ftw3-cpu", "description": "CPU only, slow for 35B"},
                    {"name": "lappy-4b-server", "description": "Runs a different, smaller model"}
                ]
            }),
        )
        .await;
    report("resource/inference-placement", &r, "jambo-gpu-5060ti", &mut failures);

    // 7. MCP tool selection (dynamic options)
    let r = plugin
        .execute_tool(
            "structured-aux.mcp",
            serde_json::json!({
                "request": "What's the disk usage on jambo?",
                "tools": [
                    {"name": "get_disk_usage", "description": "Query disk metrics from a machine"},
                    {"name": "search_web", "description": "Search the web"},
                    {"name": "send_email", "description": "Send an email"}
                ]
            }),
        )
        .await;
    report("mcp/tool-selection", &r, "get_disk_usage", &mut failures);

    // 8. Compression must be rejected on decision-only models.
    let r = plugin
        .execute_tool(
            "structured-aux.compression",
            serde_json::json!({"text": "some context to compress"}),
        )
        .await;
    match r {
        Err(_) => println!("PASS compression-rejected (decision-only model correctly errors)"),
        Ok(_) => {
            failures += 1;
            println!("FAIL compression-rejected — expected error, got Ok");
        }
    }

    println!("\n=== {} failure(s) ===", failures);
    if failures > 0 {
        std::process::exit(1);
    }
}

fn report(
    name: &str,
    result: &Result<crabjar_plugin::ToolResult, crabjar_plugin::PluginError>,
    expected: &str,
    failures: &mut i32,
) {
    match result {
        Ok(tool_result) => {
            let stdout = tool_result.stdout.trim();
            // Extract the value from {"key":"value"} output.
            let got = stdout
                .trim_start_matches('{')
                .trim_end_matches('}')
                .split(':')
                .nth(1)
                .unwrap_or(stdout)
                .trim_matches('"')
                .to_string();
            if got == expected {
                println!("PASS {} -> {}", name, stdout);
            } else {
                *failures += 1;
                println!(
                    "FAIL {} -> got {:?}, expected {:?}",
                    name,
                    got,
                    expected
                );
            }
        }
        Err(e) => {
            *failures += 1;
            println!("FAIL {} -> error: {:?}", name, e);
        }
    }
}