//! Mirror-write and fingerprint helpers: how bytes land in `~/.crabjar`.
//!
//! Kept separate from [`super::engine`] so the orchestration stays under the
//! module-size gate, and shared with [`super::fleet`] for snapshot writes.

use std::path::Path;
use std::time::UNIX_EPOCH;

/// FNV-1a over file content — a drift signal, not an integrity proof.
pub fn fingerprint(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Fingerprint a file's content; empty string when unreadable.
pub fn fingerprint_of(path: &Path) -> String {
    std::fs::read(path)
        .map(|b| fingerprint(&b))
        .unwrap_or_default()
}

/// Modification time in whole seconds since the Unix epoch (-1 when unknown).
pub fn mtime_secs(path: &Path) -> i64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(-1)
}

/// Atomic-ish copy: write `<file>.tmp` then rename; 0600 on unix.
pub fn write_mirror(mirror: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = mirror.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let tmp = mirror.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("failed to chmod {}: {e}", tmp.display()))?;
    }
    std::fs::rename(&tmp, mirror)
        .map_err(|e| format!("failed to rename into place {}: {e}", mirror.display()))?;
    Ok(())
}
