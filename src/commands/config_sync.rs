//! Thin CLI handler for `crabjar config-sync`. Core logic lives in
//! `crabjar_lib::config_sync`; this module resolves paths and shapes JSON.

use crabjar_lib::ConfigSyncCommand;
use crabjar_lib::config_sync;
use serde_json::{Value, json};
use std::path::PathBuf;

fn crabjar_dir() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or("could not determine home directory")?;
    Ok(home.join(".crabjar"))
}

fn doubt_block() -> Value {
    json!({
        "assumptions": [
            "manifest include lists capture the declarative config surface; runtime state (databases, caches, logs, locks) is intentionally out of scope",
            "fingerprints are non-cryptographic FNV-1a over file content — a drift signal, not an integrity proof"
        ],
        "blind_spots": [
            "write-source clobbering (Hermes/Studio rewriting files on exit) shows up as drift but is not prevented until the phase-2 canonical flip",
            "~/.hermes is under Syncthing (.stfolder present) — mirrors may replicate; the secret deny list mitigates but config.yaml can carry inline secrets",
            "status reads full file content for fingerprinting (fine at current config-set size, revisit if include lists grow)"
        ],
        "last_validation": chrono::Utc::now().to_rfc3339(),
        "stale_after": "7d"
    })
}

fn collect_doubt() -> Value {
    json!({
        "assumptions": [
            "lab topology (~/.crabjar/topology.toml or $LAB_TOPOLOGY_FILE) lists every machine that should report",
            "remote machines run a crabjar binary with the config-sync subcommand; SSH key auth uses the topology SshConfig (id_lab default, 0600 enforced by ssh-bastion)"
        ],
        "blind_spots": [
            "snapshot is point-in-time: it reflects each machine's last local sync, not live file content",
            "machines without a crabjar binary (e.g. Termux phones) report as unreachable — honest but not actionable until deployed",
            "version skew between local and remote SourceStatus shapes degrades to a per-machine parse error, not a failed collection"
        ],
        "last_validation": chrono::Utc::now().to_rfc3339(),
        "stale_after": "1d"
    })
}

pub async fn handle(command: ConfigSyncCommand) -> Result<Value, String> {
    let dir = crabjar_dir()?;
    match command {
        ConfigSyncCommand::Status { source } => {
            let manifest = config_sync::load_manifest(&config_sync::manifest_path(&dir))?;
            let engine = config_sync::Engine {
                crabjar_dir: &dir,
                manifest,
            };
            let report = engine.status(source.as_deref())?;
            Ok(json!({
                "success": true,
                "command": "config-sync status",
                "manifest_path": config_sync::manifest_path(&dir).display().to_string(),
                "sources": serde_json::to_value(&report.sources)
                    .map_err(|e| format!("serialize: {e}"))?,
                "doubt": doubt_block()
            }))
        }
        ConfigSyncCommand::Sync { source, dry_run } => {
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
            let manifest = config_sync::load_manifest(&config_sync::manifest_path(&dir))?;
            let engine = config_sync::Engine {
                crabjar_dir: &dir,
                manifest,
            };
            let report = engine.sync(source.as_deref(), dry_run)?;
            Ok(json!({
                "success": true,
                "command": "config-sync sync",
                "dry_run": report.dry_run,
                "last_sync": report.last_sync,
                "mirror_dir": dir.join("config").display().to_string(),
                "sources": serde_json::to_value(&report.sources)
                    .map_err(|e| format!("serialize: {e}"))?,
                "doubt": doubt_block()
            }))
        }
        ConfigSyncCommand::Manifest => {
            let path = config_sync::manifest_path(&dir);
            let manifest = config_sync::load_manifest(&path)?;
            Ok(json!({
                "success": true,
                "command": "config-sync manifest",
                "manifest_path": path.display().to_string(),
                "user_file_exists": path.is_file(),
                "sources": serde_json::to_value(&manifest)
                    .map_err(|e| format!("serialize: {e}"))?,
                "doubt": doubt_block()
            }))
        }
        ConfigSyncCommand::Init { force } => {
            let path = config_sync::manifest_path(&dir);
            if path.exists() && !force {
                return Err(format!(
                    "manifest already exists at {} (use --force to overwrite)",
                    path.display()
                ));
            }
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
            config_sync::manifest::save_manifest(&path, &config_sync::default_manifest())?;
            Ok(json!({
                "success": true,
                "command": "config-sync init",
                "manifest_path": path.display().to_string(),
                "message": "edit include/exclude lists per source, then run: crabjar config-sync sync --dry-run",
                "doubt": doubt_block()
            }))
        }
        ConfigSyncCommand::Collect {
            machine,
            remote_bin,
        } => {
            let report = config_sync::fleet::collect(&dir, machine.as_deref(), &remote_bin).await?;
            Ok(json!({
                "success": true,
                "command": "config-sync collect",
                "snapshot": dir.join("fleet/latest.json").display().to_string(),
                "report": serde_json::to_value(&report)
                    .map_err(|e| format!("serialize: {e}"))?,
                "doubt": collect_doubt()
            }))
        }
    }
}
