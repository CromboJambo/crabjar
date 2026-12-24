//! Fleet collection: aggregate per-machine config-sync state across the lab.
//!
//! Runs on the mothership (jambo): reads the lab topology via ssh-bastion,
//! collects `config-sync status` from each machine (in-process for the local
//! machine, SSH for the rest), and snapshots the result to
//! `~/.crabjar/fleet/latest.json`. Per-machine failures are soft — an
//! unreachable or stale machine is reported, never fatal.

use std::path::Path;

use serde::Deserialize;

use super::engine::Engine;
use super::manifest::{load_manifest, manifest_path};
use super::types::{FleetReport, MachineFleetStatus, SourceStatus};

/// Loose envelope for a remote `config-sync status` JSON payload. Only the
/// fields we consume are required; unknown/missing fields degrade gracefully.
#[derive(Deserialize)]
struct RemoteStatusEnvelope {
    #[serde(default)]
    sources: Vec<SourceStatus>,
}

/// Local hostname via /proc, falling back to the `hostname` command.
fn local_hostname() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|h| !h.is_empty())
        })
}

/// Parse one machine's remote status stdout into a fleet entry. Pure so it is
/// unit-testable without SSH.
fn status_from_stdout(machine: &str, stdout: &str) -> MachineFleetStatus {
    match serde_json::from_str::<RemoteStatusEnvelope>(stdout) {
        Ok(envelope) => MachineFleetStatus {
            machine: machine.to_string(),
            reachable: true,
            error: None,
            sources: envelope.sources,
        },
        Err(err) => MachineFleetStatus {
            machine: machine.to_string(),
            reachable: false,
            error: Some(format!("unparseable status payload: {err}")),
            sources: Vec::new(),
        },
    }
}

/// Collect local status in-process (no SSH hop for the mothership itself).
fn collect_local(crabjar_dir: &Path, name: &str) -> MachineFleetStatus {
    let manifest = match load_manifest(&manifest_path(crabjar_dir)) {
        Ok(m) => m,
        Err(err) => {
            return MachineFleetStatus {
                machine: name.to_string(),
                reachable: false,
                error: Some(err),
                sources: Vec::new(),
            };
        }
    };
    let engine = Engine {
        crabjar_dir,
        manifest,
    };
    match engine.status(None) {
        Ok(report) => MachineFleetStatus {
            machine: name.to_string(),
            reachable: true,
            error: None,
            sources: report.sources,
        },
        Err(err) => MachineFleetStatus {
            machine: name.to_string(),
            reachable: false,
            error: Some(err),
            sources: Vec::new(),
        },
    }
}

/// Write the fleet snapshot atomically at 0600 under `<crabjar_dir>/fleet/`.
fn write_snapshot(crabjar_dir: &Path, report: &FleetReport) -> Result<(), String> {
    let text = serde_json::to_string_pretty(report)
        .map_err(|e| format!("failed to serialize fleet report: {e}"))?;
    super::mirror::write_mirror(&crabjar_dir.join("fleet/latest.json"), text.as_bytes())
}

/// Collect config-sync status from every topology machine (or just `machine`).
pub async fn collect(
    crabjar_dir: &Path,
    machine: Option<&str>,
    remote_bin: &str,
) -> Result<FleetReport, String> {
    let mut names = crabjar_ssh_bastion::list_targets().map_err(|e| e.to_string())?;
    names.sort();
    if let Some(only) = machine {
        names.retain(|n| n == only);
        if names.is_empty() {
            return Err(format!("machine '{only}' not found in topology"));
        }
    }

    let local = local_hostname();
    let mut machines = Vec::new();
    for name in &names {
        let entry = if local.as_deref() == Some(name.as_str()) {
            collect_local(crabjar_dir, name)
        } else {
            match crabjar_ssh_bastion::execute_remote(
                name,
                remote_bin,
                &["config-sync".to_string(), "status".to_string()],
                None,
            )
            .await
            {
                Ok(stdout) => status_from_stdout(name, &stdout),
                Err(err) => MachineFleetStatus {
                    machine: name.clone(),
                    reachable: false,
                    error: Some(err.to_string()),
                    sources: Vec::new(),
                },
            }
        };
        machines.push(entry);
    }

    let report = FleetReport {
        collected_at: chrono::Utc::now().to_rfc3339(),
        machines,
    };
    write_snapshot(crabjar_dir, &report)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANNED_STATUS: &str = r#"{
        "success": true,
        "command": "config-sync status",
        "sources": [
            {
                "name": "hermes",
                "root": "/home/test/.hermes",
                "files": [],
                "skipped_secret": [],
                "summary": {"converged": 16},
                "last_sync": "2026-12-24T02:15:19+00:00"
            },
            {
                "name": "unsloth",
                "root": "/home/test/.unsloth",
                "files": [],
                "skipped_secret": [],
                "summary": {},
                "error": "source root missing: /home/test/.unsloth"
            }
        ]
    }"#;

    #[test]
    fn parses_remote_status_envelope() {
        let entry = status_from_stdout("ftw3", CANNED_STATUS);
        assert!(entry.reachable);
        assert_eq!(entry.sources.len(), 2);
        assert_eq!(entry.sources[0].summary.get("converged"), Some(&16));
        assert!(entry.sources[1].error.is_some());
    }

    #[test]
    fn garbage_payload_is_a_soft_error() {
        let entry = status_from_stdout("lappy", "not json at all");
        assert!(!entry.reachable);
        assert!(entry.error.unwrap().contains("unparseable"));
        assert!(entry.sources.is_empty());
    }

    #[test]
    fn snapshot_is_written_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let report = FleetReport {
            collected_at: "2026-12-24T00:00:00+00:00".into(),
            machines: vec![status_from_stdout("jambo", CANNED_STATUS)],
        };
        write_snapshot(dir.path(), &report).unwrap();
        let path = dir.path().join("fleet/latest.json");
        assert!(path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
