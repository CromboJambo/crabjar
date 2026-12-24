//! Manifest types, built-in defaults, load/save/merge for config-sync.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One source home to mirror from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncSource {
    /// Identifier used for the mirror subdir and state keys (e.g. "hermes").
    pub name: String,
    /// Source root; `~` is expanded against the home directory.
    pub root: String,
    /// `import` (v1, copies source -> crabjar) or `canonical` (phase 2, rejected).
    #[serde(default = "default_mode")]
    pub mode: String,
    /// Relative paths to mirror. Trailing `/` means recursive directory;
    /// anything else is an exact file. Dot-entries are never walked.
    #[serde(default)]
    pub include: Vec<String>,
    /// Relative paths/prefixes dropped after include matching.
    #[serde(default)]
    pub exclude: Vec<String>,
}

fn default_mode() -> String {
    "import".to_string()
}

/// Full manifest: an array of `[[source]]` tables.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Manifest {
    #[serde(default)]
    pub source: Vec<SyncSource>,
}

impl Manifest {
    pub fn find(&self, name: &str) -> Option<&SyncSource> {
        self.source.iter().find(|s| s.name == name)
    }
}

/// Built-in defaults: the declarative config surface of each home.
/// Runtime state (databases, caches, logs, locks, sockets) is excluded by
/// omission — only hand-curated, low-churn files are listed here.
pub fn default_manifest() -> Manifest {
    Manifest {
        source: vec![
            SyncSource {
                name: "hermes".to_string(),
                root: "~/.hermes".to_string(),
                mode: "import".to_string(),
                include: vec![
                    "config.yaml".to_string(),
                    "SOUL.md".to_string(),
                    "profile.yaml".to_string(),
                    "agents/".to_string(),
                    "workflows/".to_string(),
                    "memories/MEMORY.md".to_string(),
                    "memories/USER.md".to_string(),
                ],
                exclude: vec![],
            },
            SyncSource {
                name: "unsloth".to_string(),
                root: "~/.unsloth".to_string(),
                mode: "import".to_string(),
                include: vec![
                    "studio/skill-overrides.json".to_string(),
                    "studio/auth/agents/hermes/config.yaml".to_string(),
                    "studio/security/remote_code_approvals.json".to_string(),
                ],
                exclude: vec![],
            },
        ],
    }
}

pub fn manifest_path(crabjar_dir: &Path) -> PathBuf {
    crabjar_dir.join("config-sync.toml")
}

pub fn state_path(crabjar_dir: &Path) -> PathBuf {
    crabjar_dir.join("config-sync-state.json")
}

/// Expand a leading `~` against the home directory; other paths pass through.
pub fn expand_root(root: &str) -> PathBuf {
    if let Some(home) = dirs::home_dir() {
        if let Some(rest) = root.strip_prefix("~/") {
            return home.join(rest);
        }
        if root == "~" {
            return home;
        }
    }
    PathBuf::from(root)
}

/// Load the user manifest, merged over defaults: a user `[[source]]` with a
/// known name replaces the default entirely; unknown names are appended.
/// A missing file yields the pure defaults.
pub fn load_manifest(path: &Path) -> Result<Manifest, String> {
    if !path.exists() {
        return Ok(default_manifest());
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read manifest {}: {e}", path.display()))?;
    let user: Manifest =
        toml::from_str(&text).map_err(|e| format!("invalid manifest {}: {e}", path.display()))?;

    let defaults = default_manifest();
    let mut merged = defaults;
    for user_src in user.source {
        match merged.source.iter_mut().find(|s| s.name == user_src.name) {
            Some(slot) => *slot = user_src,
            None => merged.source.push(user_src),
        }
    }
    Ok(merged)
}

/// Serialize the manifest as TOML with a short header comment.
pub fn save_manifest(path: &Path, manifest: &Manifest) -> Result<(), String> {
    let body = toml::to_string_pretty(manifest)
        .map_err(|e| format!("failed to serialize manifest: {e}"))?;
    let header = "# crabjar config-sync manifest\n\
                  # mode \"import\" (v1) copies source -> ~/.crabjar/config/<name>/.\n\
                  # mode \"canonical\" is reserved for phase 2 and currently rejected.\n\
                  # include: trailing '/' = recursive directory; else exact file.\n\n";
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    std::fs::write(path, format!("{header}{body}"))
        .map_err(|e| format!("failed to write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_manifest_has_hermes_and_unsloth() {
        let m = default_manifest();
        assert!(m.find("hermes").is_some());
        assert!(m.find("unsloth").is_some());
        assert_eq!(m.find("hermes").unwrap().mode, "import");
    }

    #[test]
    fn missing_manifest_file_yields_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let m = load_manifest(&dir.path().join("nope.toml")).unwrap();
        assert_eq!(m.source.len(), 2);
    }

    #[test]
    fn user_source_replaces_default_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config-sync.toml");
        std::fs::write(
            &path,
            r#"
[[source]]
name = "hermes"
root = "/tmp/fake-hermes"
mode = "import"
include = ["config.yaml"]
"#,
        )
        .unwrap();
        let m = load_manifest(&path).unwrap();
        assert_eq!(m.source.len(), 2); // hermes replaced, unsloth default kept
        let h = m.find("hermes").unwrap();
        assert_eq!(h.root, "/tmp/fake-hermes");
        assert_eq!(h.include, vec!["config.yaml"]);
    }

    #[test]
    fn user_only_source_is_appended() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config-sync.toml");
        std::fs::write(
            &path,
            r#"
[[source]]
name = "custom"
root = "/tmp/custom"
include = ["a.txt"]
"#,
        )
        .unwrap();
        let m = load_manifest(&path).unwrap();
        assert_eq!(m.source.len(), 3);
        assert!(m.find("custom").is_some());
    }

    #[test]
    fn invalid_toml_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.toml");
        std::fs::write(&path, "this is not [ valid toml").unwrap();
        assert!(load_manifest(&path).is_err());
    }

    #[test]
    fn save_then_load_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config-sync.toml");
        let m = default_manifest();
        save_manifest(&path, &m).unwrap();
        let loaded = load_manifest(&path).unwrap();
        assert_eq!(loaded.source.len(), m.source.len());
        assert_eq!(loaded.find("unsloth").unwrap().include.len(), 3);
    }

    #[test]
    fn expand_root_handles_tilde() {
        let p = expand_root("~/something");
        assert!(p.to_string_lossy().ends_with("/something"));
        assert!(!p.to_string_lossy().starts_with('~'));
        let p2 = expand_root("/absolute/path");
        assert_eq!(p2, PathBuf::from("/absolute/path"));
    }
}
