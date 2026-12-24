//! Sync orchestration: drift-detect and mirror config files from source homes
//! into `~/.crabjar/config/<source>/`. Scanning/classification lives in
//! [`super::scan`], persistence in [`super::state`], shapes in [`super::types`].

use std::collections::BTreeMap;
use std::path::Path;

use super::manifest::{Manifest, SyncSource, expand_root};
use super::mirror::{fingerprint, fingerprint_of, mtime_secs, write_mirror};
use super::scan::{check_mode, mirror_rel, scan_source};
use super::state::{FileRecord, load_state, save_state};
use super::types::{
    DriftState, FileKind, FileStatus, SourceStatus, SourceSyncResult, StatusReport, SyncReport,
};

// -------------------------------------------------------------- engine ----

/// Binds the manifest to a concrete `~/.crabjar` directory.
pub struct Engine<'a> {
    pub crabjar_dir: &'a Path,
    pub manifest: Manifest,
}

impl Engine<'_> {
    fn selected_sources(&self, filter: Option<&str>) -> Result<Vec<&SyncSource>, String> {
        match filter {
            None => Ok(self.manifest.source.iter().collect()),
            Some(name) => match self.manifest.find(name) {
                Some(s) => Ok(vec![s]),
                None => Err(format!("unknown source '{name}'")),
            },
        }
    }

    /// Read-only drift report: what changed in sources since last sync.
    pub fn status(&self, filter: Option<&str>) -> Result<StatusReport, String> {
        let state = load_state(self.crabjar_dir);
        let mut sources = Vec::new();
        for src in self.selected_sources(filter)? {
            check_mode(src)?;
            let root = expand_root(&src.root);
            let prev = state.sources.get(&src.name);
            // A missing/unreadable source root is per-source, never fatal:
            // fleet machines legitimately lack some homes (phase-1 rollout).
            let entries = match scan_source(src) {
                Ok(entries) => entries,
                Err(err) => {
                    sources.push(SourceStatus {
                        name: src.name.clone(),
                        root: root.to_string_lossy().to_string(),
                        files: Vec::new(),
                        skipped_secret: vec![],
                        summary: BTreeMap::new(),
                        last_sync: prev.and_then(|s| s.last_sync.clone()),
                        error: Some(err),
                    });
                    continue;
                }
            };

            let mut files = Vec::new();
            let mut summary: BTreeMap<String, usize> = BTreeMap::new();
            for e in &entries {
                if e.kind != FileKind::Sync {
                    continue;
                }
                let drift = match prev.and_then(|s| s.files.get(&e.rel)) {
                    None => DriftState::Added,
                    Some(rec) if rec.fingerprint != fingerprint_of(&root.join(&e.rel)) => {
                        DriftState::Modified
                    }
                    Some(_) => DriftState::Converged,
                };
                let mirror = self.crabjar_dir.join(mirror_rel(&src.name, &e.rel));
                files.push(FileStatus {
                    rel: e.rel.clone(),
                    state: drift,
                    size: e.size,
                    in_mirror: mirror.is_file(),
                });
                *summary
                    .entry(format!("{drift:?}").to_lowercase())
                    .or_insert(0) += 1;
            }
            // State entries no longer present in the scan.
            if let Some(prev_state) = prev {
                let scanned: Vec<&str> = entries
                    .iter()
                    .filter(|e| e.kind == FileKind::Sync)
                    .map(|e| e.rel.as_str())
                    .collect();
                for rel in prev_state.files.keys() {
                    if !scanned.contains(&rel.as_str()) {
                        files.push(FileStatus {
                            rel: rel.clone(),
                            state: DriftState::Deleted,
                            size: 0,
                            in_mirror: self.crabjar_dir.join(mirror_rel(&src.name, rel)).is_file(),
                        });
                        *summary.entry("deleted".to_string()).or_insert(0) += 1;
                    }
                }
            }
            let skipped_secret: Vec<String> = entries
                .iter()
                .filter(|e| e.kind == FileKind::SkippedSecret)
                .map(|e| e.rel.clone())
                .collect();
            sources.push(SourceStatus {
                name: src.name.clone(),
                root: root.to_string_lossy().to_string(),
                files,
                skipped_secret,
                summary,
                last_sync: prev.and_then(|s| s.last_sync.clone()),
                error: None,
            });
        }
        Ok(StatusReport { sources })
    }

    /// Copy include-matched, non-secret files into the mirror; update state.
    pub fn sync(&self, filter: Option<&str>, dry_run: bool) -> Result<SyncReport, String> {
        let mut state = load_state(self.crabjar_dir);
        let mut results = Vec::new();
        let mut last_sync: Option<String> = None;

        for src in self.selected_sources(filter)? {
            check_mode(src)?;
            let root = expand_root(&src.root);
            // Soft per-source failure: report and continue with other sources.
            let entries = match scan_source(src) {
                Ok(entries) => entries,
                Err(err) => {
                    results.push(SourceSyncResult {
                        name: src.name.clone(),
                        copied: 0,
                        unchanged: 0,
                        skipped_secret: 0,
                        skipped_large: 0,
                        errors: vec![err],
                    });
                    continue;
                }
            };
            let source_state = state.sources.entry(src.name.clone()).or_default();

            let mut copied = 0usize;
            let mut unchanged = 0usize;
            let mut skipped_secret = 0usize;
            let mut skipped_large = 0usize;
            let mut errors: Vec<String> = Vec::new();

            for e in entries {
                match e.kind {
                    FileKind::SkippedSecret => {
                        skipped_secret += 1;
                        continue;
                    }
                    FileKind::SkippedLarge => {
                        skipped_large += 1;
                        continue;
                    }
                    FileKind::Sync => {}
                }

                let abs = root.join(&e.rel);
                let bytes = match std::fs::read(&abs) {
                    Ok(b) => b,
                    Err(err) => {
                        errors.push(format!("{}: {err}", e.rel));
                        continue;
                    }
                };
                let fp = fingerprint(&bytes);

                let prev_fp = source_state
                    .files
                    .get(&e.rel)
                    .map(|r| r.fingerprint.as_str());
                let mirror = self.crabjar_dir.join(mirror_rel(&src.name, &e.rel));
                if prev_fp == Some(fp.as_str()) && mirror.is_file() {
                    unchanged += 1;
                    continue;
                }

                if !dry_run {
                    if let Err(err) = write_mirror(&mirror, &bytes) {
                        errors.push(format!("{}: {err}", e.rel));
                        continue;
                    }
                    source_state.files.insert(
                        e.rel.clone(),
                        FileRecord {
                            size: e.size,
                            mtime: mtime_secs(&abs),
                            fingerprint: fp,
                        },
                    );
                }
                copied += 1;
            }

            if !dry_run {
                let ts = chrono::Utc::now().to_rfc3339();
                source_state.last_sync = Some(ts.clone());
                last_sync = Some(ts);
            }
            results.push(SourceSyncResult {
                name: src.name.clone(),
                copied,
                unchanged,
                skipped_secret,
                skipped_large,
                errors,
            });
        }

        if !dry_run {
            save_state(self.crabjar_dir, &state)?;
        }
        Ok(SyncReport {
            dry_run,
            sources: results,
            last_sync,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_sync::manifest::{Manifest, default_manifest};
    use crate::config_sync::types::{DriftState, MAX_FILE_BYTES};

    fn write(path: &Path, content: &str) {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn fake_home(dir: &Path) -> SyncSource {
        SyncSource {
            name: "fake".into(),
            root: dir.to_string_lossy().to_string(),
            mode: "import".into(),
            include: vec![
                "config.yaml".into(),
                "SOUL.md".into(),
                "agents/".into(),
                "secrets-dir/".into(),
                ".env".into(), // explicitly included secret — deny rail must still catch it
            ],
            exclude: vec![],
        }
    }

    fn seed(dir: &Path) {
        write(&dir.join("config.yaml"), "model: test\n");
        write(&dir.join("SOUL.md"), "# soul\n");
        write(&dir.join("agents/dev.md"), "dev agent\n");
        write(&dir.join("agents/.hidden.md"), "should not sync\n");
        write(&dir.join(".env"), "API_KEY=***\n");
        write(&dir.join("secrets-dir/token.json"), "***\n");
        write(&dir.join("state.db"), "runtime, not included\n");
    }

    #[test]
    fn sync_copies_included_files_only() {
        let home = tempfile::tempdir().unwrap();
        let cj = tempfile::tempdir().unwrap();
        seed(home.path());
        let manifest = Manifest {
            source: vec![fake_home(home.path())],
        };
        let engine = Engine {
            crabjar_dir: cj.path(),
            manifest,
        };

        let report = engine.sync(None, false).unwrap();
        // config.yaml, SOUL.md, agents/dev.md sync; .env + token.json secret-denied
        assert_eq!(report.sources[0].copied, 3);
        assert_eq!(report.sources[0].skipped_secret, 2);

        assert!(cj.path().join("config/fake/config.yaml").is_file());
        assert!(cj.path().join("config/fake/SOUL.md").is_file());
        assert!(cj.path().join("config/fake/agents/dev.md").is_file());
        assert!(!cj.path().join("config/fake/agents/.hidden.md").exists());
        assert!(!cj.path().join("config/fake/.env").exists());
        assert!(
            !cj.path()
                .join("config/fake/secrets-dir/token.json")
                .exists()
        );
        assert!(!cj.path().join("config/fake/state.db").exists());
    }

    #[test]
    fn second_sync_is_idempotent() {
        let home = tempfile::tempdir().unwrap();
        let cj = tempfile::tempdir().unwrap();
        seed(home.path());
        let manifest = Manifest {
            source: vec![fake_home(home.path())],
        };
        let engine = Engine {
            crabjar_dir: cj.path(),
            manifest,
        };

        engine.sync(None, false).unwrap();
        let second = engine.sync(None, false).unwrap();
        assert_eq!(second.sources[0].copied, 0);
        assert_eq!(second.sources[0].unchanged, 3);
    }

    #[test]
    fn drift_detects_modified_added_deleted() {
        let home = tempfile::tempdir().unwrap();
        let cj = tempfile::tempdir().unwrap();
        seed(home.path());
        let manifest = Manifest {
            source: vec![fake_home(home.path())],
        };
        let engine = Engine {
            crabjar_dir: cj.path(),
            manifest: manifest.clone(),
        };

        engine.sync(None, false).unwrap();

        // modify + add
        write(&home.path().join("config.yaml"), "model: changed\n");
        write(&home.path().join("agents/ops.md"), "ops agent\n");
        let st = engine.status(None).unwrap();
        let files = &st.sources[0].files;
        let cfg = files.iter().find(|f| f.rel == "config.yaml").unwrap();
        assert_eq!(cfg.state, DriftState::Modified);
        let ops = files.iter().find(|f| f.rel == "agents/ops.md").unwrap();
        assert_eq!(ops.state, DriftState::Added);

        // delete
        std::fs::remove_file(home.path().join("SOUL.md")).unwrap();
        let st2 = engine.status(None).unwrap();
        let soul = st2.sources[0]
            .files
            .iter()
            .find(|f| f.rel == "SOUL.md")
            .unwrap();
        assert_eq!(soul.state, DriftState::Deleted);
    }

    #[test]
    fn dry_run_writes_nothing() {
        let home = tempfile::tempdir().unwrap();
        let cj = tempfile::tempdir().unwrap();
        seed(home.path());
        let manifest = Manifest {
            source: vec![fake_home(home.path())],
        };
        let engine = Engine {
            crabjar_dir: cj.path(),
            manifest,
        };

        let report = engine.sync(None, true).unwrap();
        assert!(report.dry_run);
        assert_eq!(report.sources[0].copied, 3);
        assert!(!cj.path().join("config/fake/config.yaml").exists());
        assert!(!crate::config_sync::manifest::state_path(cj.path()).exists());
    }

    #[test]
    fn oversized_file_is_skipped() {
        let home = tempfile::tempdir().unwrap();
        let cj = tempfile::tempdir().unwrap();
        write(
            &home.path().join("big.yaml"),
            &"x".repeat((MAX_FILE_BYTES + 1) as usize),
        );
        write(&home.path().join("small.yaml"), "ok\n");
        let src = SyncSource {
            name: "fake".into(),
            root: home.path().to_string_lossy().to_string(),
            mode: "import".into(),
            include: vec!["big.yaml".into(), "small.yaml".into()],
            exclude: vec![],
        };
        let engine = Engine {
            crabjar_dir: cj.path(),
            manifest: Manifest { source: vec![src] },
        };
        let report = engine.sync(None, false).unwrap();
        assert_eq!(report.sources[0].skipped_large, 1);
        assert_eq!(report.sources[0].copied, 1);
    }

    #[test]
    fn missing_source_root_is_reported_per_source() {
        let cj = tempfile::tempdir().unwrap();
        let src = SyncSource {
            name: "ghost".into(),
            root: "/nonexistent/source/root".into(),
            mode: "import".into(),
            include: vec!["x".into()],
            exclude: vec![],
        };
        let engine = Engine {
            crabjar_dir: cj.path(),
            manifest: Manifest { source: vec![src] },
        };
        let report = engine.status(None).unwrap();
        assert!(report.sources[0].error.is_some());
        let sync_report = engine.sync(None, false).unwrap();
        assert!(!sync_report.sources[0].errors.is_empty());
    }

    #[test]
    fn unknown_filter_source_is_an_error() {
        let cj = tempfile::tempdir().unwrap();
        let engine = Engine {
            crabjar_dir: cj.path(),
            manifest: default_manifest(),
        };
        assert!(engine.status(Some("nope")).is_err());
    }

    #[test]
    fn exclude_list_drops_files() {
        let home = tempfile::tempdir().unwrap();
        let cj = tempfile::tempdir().unwrap();
        seed(home.path());
        let mut src = fake_home(home.path());
        src.exclude = vec!["agents/".into()];
        let engine = Engine {
            crabjar_dir: cj.path(),
            manifest: Manifest { source: vec![src] },
        };
        let report = engine.sync(None, false).unwrap();
        assert_eq!(report.sources[0].copied, 2); // config.yaml + SOUL.md only
        assert!(!cj.path().join("config/fake/agents/dev.md").exists());
    }

    #[test]
    fn mirrored_files_are_owner_only() {
        let home = tempfile::tempdir().unwrap();
        let cj = tempfile::tempdir().unwrap();
        seed(home.path());
        let manifest = Manifest {
            source: vec![fake_home(home.path())],
        };
        let engine = Engine {
            crabjar_dir: cj.path(),
            manifest,
        };
        engine.sync(None, false).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(cj.path().join("config/fake/config.yaml"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
