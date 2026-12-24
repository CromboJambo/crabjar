//! Source scanning: include/exclude matching, secret deny rails, mode checks.

use std::path::{Path, PathBuf};

use super::manifest::{SyncSource, expand_root};
use super::types::{FileKind, MAX_FILE_BYTES, ScanEntry};

/// Filename substrings that mark a file secret-bearing (case-insensitive).
const SECRET_DENY_SUBSTRINGS: &[&str] = &[
    ".env",
    "token",
    "secret",
    "password",
    "credential",
    "vault",
    "api_key",
    "id_rsa",
];
/// Exact filenames that are always denied.
const SECRET_DENY_EXACT: &[&str] = &["auth.json", "auth.db"];
/// Filename suffixes that are always denied.
const SECRET_DENY_SUFFIXES: &[&str] = &[".lock", ".pem", ".key"];

/// True when any path component or the filename matches a secret pattern.
pub fn is_secret_denied(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(lower.as_str());
    if SECRET_DENY_EXACT.contains(&file) {
        return true;
    }
    if SECRET_DENY_SUFFIXES.iter().any(|s| file.ends_with(s)) {
        return true;
    }
    SECRET_DENY_SUBSTRINGS.iter().any(|s| lower.contains(s))
}

fn walk_dir(base: &Path, prefix: &str, out: &mut Vec<String>) -> Result<(), String> {
    let abs = if prefix.is_empty() {
        base.to_path_buf()
    } else {
        base.join(prefix)
    };
    let entries = std::fs::read_dir(&abs)
        .map_err(|e| format!("failed to read directory {}: {e}", abs.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("directory scan error: {e}"))?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue; // dot-entries (.stfolder, .locks, ...) are never synced
        }
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let ft = entry
            .file_type()
            .map_err(|e| format!("stat error for {rel}: {e}"))?;
        if ft.is_symlink() {
            continue; // never follow symlinks out of the source root
        }
        if ft.is_dir() {
            walk_dir(base, &rel, out)?;
        } else {
            out.push(rel);
        }
    }
    Ok(())
}

struct IncludeMatcher {
    prefixes: Vec<String>,
    exact: Vec<String>,
}

impl IncludeMatcher {
    fn new(entries: &[String]) -> Self {
        let mut prefixes = Vec::new();
        let mut exact = Vec::new();
        for e in entries {
            if let Some(pfx) = e.strip_suffix('/') {
                prefixes.push(pfx.to_string());
            } else {
                exact.push(e.clone());
            }
        }
        Self { prefixes, exact }
    }

    fn matches(&self, rel: &str) -> bool {
        if self.exact.iter().any(|e| e == rel) {
            return true;
        }
        self.prefixes
            .iter()
            .any(|p| rel == p || rel.starts_with(&format!("{p}/")))
    }
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Collect candidate files for one source: include-matched, exclude-filtered,
/// classified (sync / secret / large). A missing source root is an error.
pub fn scan_source(src: &SyncSource) -> Result<Vec<ScanEntry>, String> {
    let root = expand_root(&src.root);
    if !root.is_dir() {
        return Err(format!("source root missing: {}", root.display()));
    }

    let exclude = IncludeMatcher::new(&src.exclude);

    // Gather raw candidates from includes.
    let mut candidates: Vec<String> = Vec::new();
    for entry in &src.include {
        if let Some(pfx) = entry.strip_suffix('/') {
            let dir = root.join(pfx);
            if dir.is_dir() {
                walk_dir(&root, pfx, &mut candidates)?;
            }
        } else {
            let file = root.join(entry);
            if file.is_file() {
                candidates.push(entry.clone());
            }
        }
    }
    candidates.sort();
    candidates.dedup();

    let mut entries = Vec::new();
    for rel in candidates {
        if exclude.matches(&rel) {
            continue;
        }
        let abs = root.join(&rel);
        let size = file_size(&abs);
        let kind = if is_secret_denied(&rel) {
            FileKind::SkippedSecret
        } else if size > MAX_FILE_BYTES {
            FileKind::SkippedLarge
        } else {
            FileKind::Sync
        };
        entries.push(ScanEntry { rel, kind, size });
    }
    Ok(entries)
}

/// Mirror-relative path for a source file: `config/<source>/<rel>`.
pub fn mirror_rel(src_name: &str, rel: &str) -> PathBuf {
    Path::new("config").join(src_name).join(rel)
}

/// Validate the source mode before any work. Phase 2 (`canonical`) is a
/// recorded deferral, not an abandoned option — reject loudly until built.
pub fn check_mode(src: &SyncSource) -> Result<(), String> {
    match src.mode.as_str() {
        "import" => Ok(()),
        "canonical" => Err(format!(
            "source '{}' has mode=canonical; phase-2 writeback/symlink flip is not \
             implemented yet (v1 imports only)",
            src.name
        )),
        other => Err(format!(
            "source '{}' has unknown mode '{other}' (expected 'import')",
            src.name
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_secret_denied_catches_common_patterns() {
        assert!(is_secret_denied(".env"));
        assert!(is_secret_denied(".env.bak-20261201"));
        assert!(is_secret_denied("auth.json"));
        assert!(!is_secret_denied("studio/auth/agents/hermes/config.yaml"));
        assert!(is_secret_denied("gateway_token.json"));
        assert!(is_secret_denied("vault/vault.json.enc"));
        assert!(is_secret_denied("some.lock"));
        assert!(is_secret_denied("key.pem"));
        assert!(!is_secret_denied("config.yaml"));
        assert!(!is_secret_denied("agents/dev.md"));
        assert!(!is_secret_denied("skill-overrides.json"));
    }

    #[test]
    fn canonical_mode_is_rejected() {
        let src = SyncSource {
            name: "x".into(),
            root: "/tmp".into(),
            mode: "canonical".into(),
            include: vec![],
            exclude: vec![],
        };
        assert!(check_mode(&src).is_err());
    }

    #[test]
    fn unknown_mode_is_rejected() {
        let src = SyncSource {
            name: "x".into(),
            root: "/tmp".into(),
            mode: "teleport".into(),
            include: vec![],
            exclude: vec![],
        };
        assert!(check_mode(&src).is_err());
    }

    #[test]
    fn import_mode_passes() {
        let src = SyncSource {
            name: "x".into(),
            root: "/tmp".into(),
            mode: "import".into(),
            include: vec![],
            exclude: vec![],
        };
        assert!(check_mode(&src).is_ok());
    }

    #[test]
    fn scan_classifies_secret_and_large_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ok.yaml"), "fine").unwrap();
        std::fs::write(dir.path().join(".env"), "X=***").unwrap();
        std::fs::write(
            dir.path().join("big.bin"),
            vec![0u8; (MAX_FILE_BYTES + 1) as usize],
        )
        .unwrap();
        let src = SyncSource {
            name: "t".into(),
            root: dir.path().to_string_lossy().to_string(),
            mode: "import".into(),
            include: vec!["ok.yaml".into(), ".env".into(), "big.bin".into()],
            exclude: vec![],
        };
        let entries = scan_source(&src).unwrap();
        let kind = |rel: &str| entries.iter().find(|e| e.rel == rel).unwrap().kind;
        assert_eq!(kind("ok.yaml"), FileKind::Sync);
        assert_eq!(kind(".env"), FileKind::SkippedSecret);
        assert_eq!(kind("big.bin"), FileKind::SkippedLarge);
    }

    #[test]
    fn scan_missing_root_is_an_error() {
        let src = SyncSource {
            name: "ghost".into(),
            root: "/nonexistent/source/root".into(),
            mode: "import".into(),
            include: vec!["x".into()],
            exclude: vec![],
        };
        assert!(scan_source(&src).is_err());
    }
}
