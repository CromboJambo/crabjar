//! Picker — orchestrates selection and activation over a capability catalog.
//!
//! The picker holds the projected catalog (skills + tools), a session-scoped
//! [`ActivationStore`], and a [`SelectionStrategy`]. It proposes activations
//! (`select`), commits them (`apply`), and supports direct toggles (`activate` /
//! `deactivate`).

use crate::activation::{ActivationSource, ActivationStore};
use crate::capability::{Capability, Selection, TaskContext};
use crate::error::{PickerError, Result};
use crate::strategy::SelectionStrategy;

/// The capability picker: catalog + activation store + selection strategy.
pub struct Picker<'a> {
    capabilities: Vec<Capability>,
    store: ActivationStore<'a>,
    strategy: Box<dyn SelectionStrategy>,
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
        }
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
        self.strategy.select(ctx, &self.capabilities)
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
        Ok(())
    }

    /// Explicitly activate a capability for `session` (source = manual).
    ///
    /// # Errors
    /// Propagates store failures; errors if the id is not in the catalog.
    pub fn activate(&self, session: &str, cap_id: &str) -> Result<()> {
        self.get(cap_id)?;
        self.store
            .set_active(session, cap_id, true, ActivationSource::Manual)
    }

    /// Explicitly deactivate a capability for `session` (source = manual).
    ///
    /// # Errors
    /// Propagates store failures; errors if the id is not in the catalog.
    pub fn deactivate(&self, session: &str, cap_id: &str) -> Result<()> {
        self.get(cap_id)?;
        self.store
            .set_active(session, cap_id, false, ActivationSource::Manual)
    }

    /// Capabilities currently active in `session`, joined with the catalog.
    ///
    /// # Errors
    /// Propagates store failures.
    pub fn list_active(&self, session: &str) -> Result<Vec<Capability>> {
        let active = self.store.list_active(session)?;
        Ok(self
            .capabilities
            .iter()
            .filter(|c| active.contains(&c.id))
            .cloned()
            .collect())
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
}
