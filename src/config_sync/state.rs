//! Persistent sync state: per-source file fingerprints recorded at last sync.
//! Stored as JSON at `~/.crabjar/config-sync-state.json` — inspectable, no DB.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SyncState {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub sources: BTreeMap<String, SourceState>,
}

fn default_version() -> u32 {
    1
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SourceState {
    #[serde(default)]
    pub last_sync: Option<String>,
    #[serde(default)]
    pub files: BTreeMap<String, FileRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRecord {
    pub size: u64,
    pub mtime: i64,
    pub fingerprint: String,
}

/// Load state; a missing or corrupt file yields an empty state (fresh start).
pub fn load_state(crabjar_dir: &Path) -> SyncState {
    let path = super::manifest::state_path(crabjar_dir);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save_state(crabjar_dir: &Path, state: &SyncState) -> Result<(), String> {
    let path = super::manifest::state_path(crabjar_dir);
    let text = serde_json::to_string_pretty(state)
        .map_err(|e| format!("failed to serialize state: {e}"))?;
    std::fs::write(&path, text).map_err(|e| format!("failed to write state: {e}"))?;
    Ok(())
}
