//! Shared types for config-sync: scan classification, drift states, reports.

use serde::{Deserialize, Serialize};

/// Files larger than this are skipped (reported), never copied.
pub const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    /// Will be mirrored.
    Sync,
    /// Matched include but denied as secret-bearing; never copied.
    SkippedSecret,
    /// Matched include but exceeds [`MAX_FILE_BYTES`].
    SkippedLarge,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanEntry {
    pub rel: String,
    pub kind: FileKind,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftState {
    /// Mirror matches the last sync record.
    Converged,
    /// Source content changed since last sync.
    Modified,
    /// New in source since last sync.
    Added,
    /// Gone from source (or no longer matched) but present in state.
    Deleted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileStatus {
    pub rel: String,
    pub state: DriftState,
    pub size: u64,
    pub in_mirror: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceStatus {
    pub name: String,
    pub root: String,
    #[serde(default)]
    pub files: Vec<FileStatus>,
    #[serde(default)]
    pub skipped_secret: Vec<String>,
    #[serde(default)]
    pub summary: std::collections::BTreeMap<String, usize>,
    /// When this source was last synced on the reporting machine.
    #[serde(default)]
    pub last_sync: Option<String>,
    /// Set when the source could not be scanned (e.g. root missing here).
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusReport {
    #[serde(default)]
    pub sources: Vec<SourceStatus>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceSyncResult {
    pub name: String,
    pub copied: usize,
    pub unchanged: usize,
    pub skipped_secret: usize,
    pub skipped_large: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncReport {
    pub dry_run: bool,
    pub sources: Vec<SourceSyncResult>,
    pub last_sync: Option<String>,
}

/// One machine's contribution to a fleet collection.
#[derive(Debug, Clone, Serialize)]
pub struct MachineFleetStatus {
    pub machine: String,
    /// False when SSH/parse/local-status failed; `error` says why.
    pub reachable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub sources: Vec<SourceStatus>,
}

/// Aggregated fleet view collected on the mothership.
#[derive(Debug, Clone, Serialize)]
pub struct FleetReport {
    pub collected_at: String,
    pub machines: Vec<MachineFleetStatus>,
}
