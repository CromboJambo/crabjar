//! Picker — orchestrates selection and activation over a capability catalog.
//!
//! The picker holds the projected catalog (skills + tools), a session-scoped
//! [`ActivationStore`], and a [`SelectionStrategy`]. It proposes activations
//! (`select`), commits them (`apply`), and supports direct toggles (`activate` /
//! `deactivate`).

use crate::activation::{ActivationSource, ActivationStore};
use crate::capability::{Capability, Selection, TaskContext};
use crate::error::{PickerError, Result};
use crate::stats::UsageStats;
use crate::strategy::SelectionStrategy;
use crate::usage::{EventSource, EventType, UsageEvent, UsageSink};

/// Task digests retain the first N *chars* of a task description (spec §3:
/// enough to cluster tasks by domain without retaining full prompts).
const TASK_DIGEST_CHARS: usize = 120;

/// The capability picker: catalog + activation store + selection strategy.
pub struct Picker<'a> {
    capabilities: Vec<Capability>,
    store: ActivationStore<'a>,
    strategy: Box<dyn SelectionStrategy>,
    /// Always-on core: active in every session regardless of selection.
    core: Vec<String>,
    /// Optional usage telemetry: sink + the surface label (spec §2). When
    /// `None`, capture is off and picker behavior is exactly as before.
    usage: Option<(&'a dyn UsageSink, EventSource)>,
}

impl<'a> Picker<'a> {
    /// Build a picker from a projected catalog, an activation store, and a strategy.
    #[must_use]
    pub fn new(
        capabilities: Vec<Capability>,
        store: ActivationStore<'a>,
        strategy: Box<dyn SelectionStrategy>,
    ) -> Self {
        Self {
            capabilities,
            store,
            strategy,
            core: Vec::new(),
            usage: None,
        }
    }

    /// Attach a usage-telemetry sink (builder). Every operation boundary
    /// (`select`/`apply`/`activate`/`deactivate`) then records one event
    /// labeled with `source` (spec §2: CLI and MCP share this chokepoint).
    #[must_use]
    pub fn with_usage(mut self, sink: &'a dyn UsageSink, source: EventSource) -> Self {
        self.usage = Some((sink, source));
        self
    }

    /// Set the always-on core capability ids (builder).
    ///
    /// Core capabilities are active in every session; explicit deactivation
    /// of a core id is rejected and model proposals cannot turn them off.
    #[must_use]
    pub fn with_core(mut self, core: Vec<String>) -> Self {
        self.core = core;
        self
    }

    /// The always-on core ids (empty by default).
    #[must_use]
    pub fn core_ids(&self) -> &[String] {
        &self.core
    }

    /// Add a capability to the always-on core set (persists to the store).
    ///
    /// Validates the id exists in the catalog. The change is visible to pickers
    /// constructed afterwards; this instance's in-memory view is unchanged until
    /// rebuild (CLI/MCP construct per invocation, so this is a non-issue there).
    /// Returns the updated core list from the store.
    ///
    /// # Errors
    /// [`PickerError::CapabilityNotFound`] if `id` is not in the catalog;
    /// otherwise propagates store failures.
    pub fn add_core(&self, id: &str) -> Result<Vec<String>> {
        self.get(id)?;
        self.store.add_core(id)?;
        self.store.list_core()
    }

    /// Remove a capability from the always-on core set (persists to the store).
    /// Returns the updated core list. No catalog validation — removal is safe
    /// even for ids no longer projected.
    ///
    /// # Errors
    /// Propagates store failures.
    pub fn remove_core(&self, id: &str) -> Result<Vec<String>> {
        self.store.remove_core(id)?;
        self.store.list_core()
    }

    /// The full catalog (skills + tools), in projection order.
    #[must_use]
    pub fn catalog(&self) -> &[Capability] {
        &self.capabilities
    }

    /// Look up a capability by id.
    ///
    /// # Errors
    /// [`PickerError::CapabilityNotFound`] if no capability has `id`.
    pub fn get(&self, id: &str) -> Result<&Capability> {
        self.capabilities
            .iter()
            .find(|c| c.id == id)
            .ok_or_else(|| PickerError::CapabilityNotFound(id.to_string()))
    }

    /// Propose activations for a task without committing them.
    ///
    /// # Errors
    /// Propagates strategy failures.
    pub fn select(&self, ctx: &TaskContext) -> Result<Selection> {
        let sel = self.strategy.select(ctx, &self.capabilities)?;
        // Flywheel capture: every proposal is recorded, including empty ones —
        // "silence is a deliberate choice" is itself a signal (spec §2).
        self.emit(
            EventType::Proposed,
            &ctx.session_id,
            &sel.activate,
            Some(&ctx.description),
            Some(&sel.rationale),
        );
        Ok(sel)
    }

    /// Commit a selection: activate its capabilities for `session` (source = picker).
    ///
    /// # Errors
    /// Propagates store failures; validates each id exists in the catalog.
    pub fn apply(&self, session: &str, sel: &Selection) -> Result<()> {
        for id in &sel.activate {
            self.get(id)?; // validate existence before activating
            self.store
                .set_active(session, id, true, ActivationSource::Picker)?;
        }
        for id in &sel.deactivate {
            if self.core.contains(id) {
                continue; // core overrides model proposals
            }
            self.get(id)?;
            self.store
                .set_active(session, id, false, ActivationSource::Picker)?;
        }
        // Applied carries the committed activation set; the rationale preserves
        // the full story (including any deactivation reasoning).
        self.emit(
            EventType::Applied,
            session,
            &sel.activate,
            None,
            Some(&sel.rationale),
        );
        Ok(())
    }

    /// Explicitly activate a capability for `session` (source = manual).
    ///
    /// # Errors
    /// Propagates store failures; errors if the id is not in the catalog.
    pub fn activate(&self, session: &str, cap_id: &str) -> Result<()> {
        self.get(cap_id)?;
        self.store
            .set_active(session, cap_id, true, ActivationSource::Manual)?;
        self.emit(
            EventType::Activated,
            session,
            std::slice::from_ref(&cap_id.to_string()),
            None,
            None,
        );
        Ok(())
    }

    /// Explicitly deactivate a capability for `session` (source = manual).
    ///
    /// # Errors
    /// Propagates store failures; errors if the id is not in the catalog or
    /// is a core member (§10.2: core is immune to explicit deactivation).
    pub fn deactivate(&self, session: &str, cap_id: &str) -> Result<()> {
        self.get(cap_id)?;
        if self.core.iter().any(|c| c == cap_id) {
            return Err(PickerError::CoreCapability(cap_id.to_string()));
        }
        self.store
            .set_active(session, cap_id, false, ActivationSource::Manual)?;
        self.emit(
            EventType::Deactivated,
            session,
            std::slice::from_ref(&cap_id.to_string()),
            None,
            None,
        );
        Ok(())
    }

    /// Capabilities currently active in `session`, joined with the catalog.
    ///
    /// # Errors
    /// Propagates store failures.
    pub fn list_active(&self, session: &str) -> Result<Vec<Capability>> {
        let mut active = self.store.list_active(session)?;
        for id in &self.core {
            if !active.contains(id) {
                active.push(id.clone());
            }
        }
        Ok(self
            .capabilities
            .iter()
            .filter(|c| active.contains(&c.id))
            .cloned()
            .collect())
    }

    /// Usage telemetry report over captured events (flywheel measurement).
    ///
    /// `since_days` restricts to a rolling window; `session` restricts to one
    /// session. The catalog doubles as the known-id set for the zero-usage
    /// report. Missing capture schema is an empty report, not an error.
    ///
    /// # Errors
    /// Propagates store/analysis failures.
    pub fn usage_stats(
        &self,
        since_days: Option<u32>,
        session: Option<&str>,
    ) -> Result<UsageStats> {
        let conn = self.store.conn();
        let since = match since_days {
            Some(days) => Some(crate::usage::since_bound(conn, i64::from(days))?),
            None => None,
        };
        let known_ids: Vec<String> = self.capabilities.iter().map(|c| c.id.clone()).collect();
        crate::stats::compute_stats(conn, since.as_deref(), session, &known_ids)
    }

    /// Record one usage event at an operation boundary (spec §2 chokepoint).
    ///
    /// Capture is strictly additive: with no sink wired this is a no-op, and
    /// sink or clock failures are logged and swallowed — telemetry must never
    /// break selection (principle 5). The task digest keeps the first 120
    /// *chars* (char-boundary safe) for minimal retention (spec §3/§7).
    fn emit(
        &self,
        event_type: EventType,
        session: &str,
        capability_ids: &[String],
        task_digest: Option<&str>,
        rationale: Option<&str>,
    ) {
        let Some((sink, source)) = self.usage else {
            return;
        };
        let timestamp = match crate::usage::now_rfc3339(self.store.conn()) {
            Ok(ts) => ts,
            Err(e) => {
                tracing::warn!(error = %e, "usage capture: clock read failed; event dropped");
                return;
            }
        };
        let event = UsageEvent {
            timestamp,
            session_id: session.to_string(),
            event_type,
            source,
            capability_ids: capability_ids.to_vec(),
            task_digest: task_digest.map(|d| d.chars().take(TASK_DIGEST_CHARS).collect()),
            rationale: rationale.map(str::to_string),
        };
        if let Err(e) = sink.record(&event) {
            tracing::warn!(error = %e, "usage capture failed; selection unaffected");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::CapabilityKind;
    use crate::strategy::TriggerMatcher;
    use rusqlite::Connection;

    fn cap(id: &str, name: &str, desc: &str) -> Capability {
        Capability {
            id: id.to_string(),
            name: name.to_string(),
            kind: CapabilityKind::Skill,
            description: desc.to_string(),
            triggers: Vec::new(),
            tags: Vec::new(),
            origin: "skills-dir".to_string(),
            execution_policy: "low_risk".to_string(),
            trust_layer: 3,
        }
    }

    /// Build a picker over `conn` (caller owns the connection; no unsafe needed).
    fn build_picker(conn: &Connection) -> Picker<'_> {
        let store = ActivationStore::new(conn);
        store.init().unwrap();
        let caps = vec![
            cap(
                "skill:cargo-graph",
                "cargo-graph",
                "Dependency graph analysis for Cargo.toml",
            ),
            cap("skill:cooking", "cooking", "Recipes and kitchen techniques"),
        ];
        Picker::new(caps, store, Box::new(TriggerMatcher::default()))
    }

    #[test]
    fn select_then_apply_activates_match() {
        let conn = Connection::open_in_memory().unwrap();
        let p = build_picker(&conn);
        let ctx = TaskContext {
            description: "analyze the Cargo.toml dependency graph".to_string(),
            tags: vec![],
            session_id: "s1".to_string(),
        };
        let sel = p.select(&ctx).unwrap();
        p.apply("s1", &sel).unwrap();

        let active = p.list_active("s1").unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, "skill:cargo-graph");
    }

    #[test]
    fn manual_toggle_round_trip() {
        let conn = Connection::open_in_memory().unwrap();
        let p = build_picker(&conn);
        p.activate("s1", "skill:cooking").unwrap();
        assert_eq!(p.list_active("s1").unwrap().len(), 1);
        p.deactivate("s1", "skill:cooking").unwrap();
        assert!(p.list_active("s1").unwrap().is_empty());
    }

    #[test]
    fn activate_unknown_id_errors() {
        let conn = Connection::open_in_memory().unwrap();
        let p = build_picker(&conn);
        let err = p.activate("s1", "skill:nope");
        assert!(matches!(err, Err(PickerError::CapabilityNotFound(_))));
    }

    #[test]
    fn sessions_do_not_leak_activations() {
        let conn = Connection::open_in_memory().unwrap();
        let p = build_picker(&conn);
        p.activate("s1", "skill:cooking").unwrap();
        assert_eq!(p.list_active("s1").unwrap().len(), 1);
        assert!(p.list_active("s2").unwrap().is_empty());
    }

    #[test]
    fn catalog_exposes_all_capabilities() {
        let conn = Connection::open_in_memory().unwrap();
        let p = build_picker(&conn);
        assert_eq!(p.catalog().len(), 2);
    }

    #[test]
    fn core_capabilities_are_always_active() {
        let conn = Connection::open_in_memory().unwrap();
        let p = build_picker(&conn).with_core(vec!["skill:cargo-graph".to_string()]);
        // No session rows at all — the core still shows.
        let active = p.list_active("s1").unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, "skill:cargo-graph");
    }

    #[test]
    fn explicit_deactivate_of_core_errors() {
        let conn = Connection::open_in_memory().unwrap();
        let p = build_picker(&conn).with_core(vec!["skill:cooking".to_string()]);
        let err = p.deactivate("s1", "skill:cooking");
        assert!(matches!(err, Err(PickerError::CoreCapability(_))));
    }

    #[test]
    fn apply_deactivates_non_core_but_never_core() {
        let conn = Connection::open_in_memory().unwrap();
        let p = build_picker(&conn).with_core(vec!["skill:cargo-graph".to_string()]);
        p.activate("s1", "skill:cooking").unwrap();
        p.activate("s1", "skill:cargo-graph").unwrap();
        let sel = Selection {
            activate: vec![],
            deactivate: vec!["skill:cooking".into(), "skill:cargo-graph".into()],
            rationale: String::new(),
            confidence: 0.0,
        };
        p.apply("s1", &sel).unwrap();
        let active = p.list_active("s1").unwrap();
        // Core survives the proposal; cooking is gone.
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, "skill:cargo-graph");
    }

    #[test]
    fn add_core_validates_catalog() {
        let conn = Connection::open_in_memory().unwrap();
        let p = build_picker(&conn);
        assert!(matches!(
            p.add_core("skill:nope"),
            Err(PickerError::CapabilityNotFound(_))
        ));
        let core = p.add_core("skill:cargo-graph").unwrap();
        assert_eq!(core, vec!["skill:cargo-graph".to_string()]);
    }

    #[test]
    fn core_persists_across_picker_rebuilds() {
        let conn = Connection::open_in_memory().unwrap();
        build_picker(&conn).add_core("skill:cooking").unwrap();
        // Simulate CLI/MCP wiring: a fresh picker loads persisted core from the store.
        let store = ActivationStore::new(&conn);
        let p = build_picker(&conn).with_core(store.list_core().unwrap());
        let active = p.list_active("fresh-session").unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, "skill:cooking");
    }
}
