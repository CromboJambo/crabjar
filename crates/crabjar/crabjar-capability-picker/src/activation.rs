//! Session-scoped activation store — tracks which capabilities are ON.
//!
//! Activation state is separate from the catalog: the registry says what *exists*,
//! this store says what is *active* for a given session/task. Keyed by
//! `(session_id, capability_id)` so concurrent tasks never interfere.

use crate::error::Result;
use rusqlite::{Connection, params};

const ACTIVATION_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS capability_activations (
    session_id    TEXT NOT NULL,
    capability_id TEXT NOT NULL,
    active        INTEGER NOT NULL,
    source        TEXT NOT NULL DEFAULT 'manual',
    activated_at  TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (session_id, capability_id)
);
CREATE INDEX IF NOT EXISTS idx_activation_session ON capability_activations(session_id);
"#;

/// How a capability became active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivationSource {
    /// Chosen by the picker's selection strategy.
    Picker,
    /// Toggled explicitly by an agent/user.
    Manual,
    /// Part of a seeded always-on core.
    Default,
}

impl ActivationSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Picker => "picker",
            Self::Manual => "manual",
            Self::Default => "default",
        }
    }
}

/// SQLite-backed activation store scoped to a connection.
pub struct ActivationStore<'a> {
    conn: &'a Connection,
}

impl<'a> ActivationStore<'a> {
    /// Create a store over an existing connection (caller owns the connection).
    #[must_use]
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Ensure the activation schema exists.
    pub fn init(&self) -> Result<()> {
        self.conn.execute_batch(ACTIVATION_SCHEMA)?;
        Ok(())
    }

    /// Set activation state for a capability in a session (upsert).
    pub fn set_active(
        &self,
        session: &str,
        cap_id: &str,
        active: bool,
        source: ActivationSource,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO capability_activations (session_id, capability_id, active, source, activated_at)
             VALUES (?1, ?2, ?3, ?4, datetime('now'))
             ON CONFLICT(session_id, capability_id) DO UPDATE SET
               active = excluded.active,
               source = excluded.source,
               activated_at = excluded.activated_at",
            params![session, cap_id, i64::from(active), source.as_str()],
        )?;
        Ok(())
    }

    /// Whether a capability is active in a session (false if never set).
    pub fn is_active(&self, session: &str, cap_id: &str) -> Result<bool> {
        let result = self.conn.query_row(
            "SELECT active FROM capability_activations WHERE session_id = ?1 AND capability_id = ?2",
            params![session, cap_id],
            |row| row.get::<_, i64>(0),
        );
        match result {
            Ok(v) => Ok(v != 0),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Capability ids active in a session, in activation order.
    pub fn list_active(&self, session: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT capability_id FROM capability_activations
             WHERE session_id = ?1 AND active = 1 ORDER BY activated_at",
        )?;
        let rows = stmt.query_map(params![session], |row| row.get::<_, String>(0))?;
        Ok(rows.filter_map(std::result::Result::ok).collect())
    }

    /// Drop all activation state for a session.
    pub fn clear_session(&self, session: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM capability_activations WHERE session_id = ?1",
            params![session],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_and_query_active() {
        let conn = Connection::open_in_memory().unwrap();
        let s = ActivationStore::new(&conn);
        s.init().unwrap();
        assert!(!s.is_active("s1", "skill:x").unwrap());
        s.set_active("s1", "skill:x", true, ActivationSource::Picker)
            .unwrap();
        assert!(s.is_active("s1", "skill:x").unwrap());
    }

    #[test]
    fn sessions_are_isolated() {
        let conn = Connection::open_in_memory().unwrap();
        let s = ActivationStore::new(&conn);
        s.init().unwrap();
        s.set_active("s1", "skill:a", true, ActivationSource::Manual)
            .unwrap();
        assert!(s.is_active("s1", "skill:a").unwrap());
        assert!(!s.is_active("s2", "skill:a").unwrap());
    }

    #[test]
    fn deactivate_flips_state() {
        let conn = Connection::open_in_memory().unwrap();
        let s = ActivationStore::new(&conn);
        s.init().unwrap();
        s.set_active("s1", "skill:x", true, ActivationSource::Picker)
            .unwrap();
        s.set_active("s1", "skill:x", false, ActivationSource::Manual)
            .unwrap();
        assert!(!s.is_active("s1", "skill:x").unwrap());
        assert!(s.list_active("s1").unwrap().is_empty());
    }

    #[test]
    fn list_active_returns_activated_ids() {
        let conn = Connection::open_in_memory().unwrap();
        let s = ActivationStore::new(&conn);
        s.init().unwrap();
        s.set_active("s1", "skill:a", true, ActivationSource::Picker)
            .unwrap();
        s.set_active("s1", "tool:b", true, ActivationSource::Manual)
            .unwrap();
        s.set_active("s1", "skill:c", false, ActivationSource::Manual)
            .unwrap();
        let active = s.list_active("s1").unwrap();
        assert_eq!(active.len(), 2);
        assert!(active.contains(&"skill:a".to_string()));
        assert!(active.contains(&"tool:b".to_string()));
    }

    #[test]
    fn clear_session_removes_all() {
        let conn = Connection::open_in_memory().unwrap();
        let s = ActivationStore::new(&conn);
        s.init().unwrap();
        s.set_active("s1", "skill:a", true, ActivationSource::Picker)
            .unwrap();
        s.clear_session("s1").unwrap();
        assert!(s.list_active("s1").unwrap().is_empty());
    }
}
