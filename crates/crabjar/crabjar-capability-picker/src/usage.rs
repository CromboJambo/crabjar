//! Usage telemetry capture — the "telemetry captures how" half of the flywheel.
//!
//! [`UsageSink`] is the transport-agnostic port (glass seam, same pattern as
//! [`crate::decision::DecisionClient`]); [`SqliteUsageSink`] is the concrete that
//! writes batch rows to the picker's own activations DB. The picker emits at its
//! operation boundaries (`select`/`apply`/`activate`/`deactivate`), so every
//! surface wired through a sink — CLI, MCP — is captured by the same code path.
//!
//! Capture is strictly additive: with no sink wired, picker behavior is unchanged;
//! sink failures are logged and never break selection (spec §1 principle 5).
//! See `specs/ACTIVE/SKILL-TELEMETRY-FLYWHEEL-SPEC.md`.

use crate::error::Result;
use rusqlite::{Connection, params};

/// What happened to a set of capabilities in one picker operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventType {
    /// A selection was proposed (not necessarily committed).
    Proposed,
    /// A proposed selection was committed for a session.
    Applied,
    /// A capability was explicitly activated for a session.
    Activated,
    /// A capability was explicitly deactivated for a session.
    Deactivated,
}

impl EventType {
    /// Storage/serialization form (lowercase).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Applied => "applied",
            Self::Activated => "activated",
            Self::Deactivated => "deactivated",
        }
    }
}

/// Which surface produced the event. `Runtime` is reserved for phase 3
/// (exec-pipeline correlation), per spec §6.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventSource {
    /// Emitted through the `crabjar capability` CLI.
    Cli,
    /// Emitted through the MCP capability tools.
    Mcp,
    /// Emitted by the runtime exec pipeline (phase 3; not yet wired).
    Runtime,
}

impl EventSource {
    /// Storage/serialization form (lowercase).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Mcp => "mcp",
            Self::Runtime => "runtime",
        }
    }
}

/// One captured usage event: a batch row describing a single picker operation.
///
/// Capability ids travel inline (one row per operation, not per capability);
/// per-capability views are a query-time concern (spec §3, Q2 decision).
#[derive(Debug, Clone)]
pub struct UsageEvent {
    /// RFC3339 timestamp (`SecondsFormat::Secs`, `Z` suffix) — fixed format so
    /// lexicographic comparison is chronological.
    pub timestamp: String,
    /// Session the operation targeted.
    pub session_id: String,
    /// Which operation this event records.
    pub event_type: EventType,
    /// Which surface emitted it.
    pub source: EventSource,
    /// Capability ids touched by the operation (batch row).
    pub capability_ids: Vec<String>,
    /// First 120 chars of the task description, when the operation had one
    /// (`select`); enough to cluster tasks by domain without retaining full
    /// prompts (data-ownership minimal retention, spec §3/§7).
    pub task_digest: Option<String>,
    /// Selection rationale verbatim — fired-rule names make rule-effectiveness
    /// analysis possible without re-running selections (spec §3).
    pub rationale: Option<String>,
}

/// Transport-agnostic usage capture port — the glass seam for telemetry sinks.
///
/// Implementations may write to SQLite, flight.db via `crates/telemetry`
/// (phase 3 migration path), or a test mock. The picker crate never depends on
/// a concrete storage beyond its own store's schema.
///
/// No `Send + Sync` bound: the picker is used single-threaded per invocation
/// (same posture as [`crate::activation::ActivationStore`], whose `&Connection`
/// borrow this sink shares). Add bounds when a cross-thread consumer appears.
pub trait UsageSink {
    /// Record one usage event. Failures are the caller's to handle; the picker
    /// logs and continues (capture must never break selection).
    fn record(&self, event: &UsageEvent) -> Result<()>;
}

const USAGE_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS usage_events (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    timestamp      TEXT NOT NULL,
    session_id     TEXT NOT NULL,
    event_type     TEXT NOT NULL,
    source         TEXT NOT NULL,
    capability_ids TEXT NOT NULL,
    task_digest    TEXT,
    rationale      TEXT
);
CREATE INDEX IF NOT EXISTS idx_usage_session ON usage_events(session_id);
CREATE INDEX IF NOT EXISTS idx_usage_time ON usage_events(timestamp);
"#;

/// Ensure the `usage_events` schema exists on a connection (idempotent).
pub fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(USAGE_SCHEMA)?;
    Ok(())
}

/// Whether the `usage_events` table exists on a connection.
pub fn has_schema(conn: &Connection) -> Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'usage_events'",
        [],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// Current UTC time as fixed-format RFC3339 (`YYYY-MM-DDTHH:MM:SSZ`),
/// generated by the same SQLite engine that stores the events. Format
/// consistency with [`since_bound`] is guaranteed by construction, and no
/// chrono formatting feature is required.
pub fn now_rfc3339(conn: &Connection) -> Result<String> {
    Ok(
        conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now')", [], |r| {
            r.get(0)
        })?,
    )
}

/// RFC3339 lower bound `days` before now — the `--since <days>` window cut,
/// computed by the store's engine so it matches [`now_rfc3339`] stamping.
pub fn since_bound(conn: &Connection, days: i64) -> Result<String> {
    Ok(conn.query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-' || ?1 || ' days')",
        params![days],
        |r| r.get(0),
    )?)
}

/// SQLite-backed [`UsageSink`] writing to the picker's activations DB (spec §8
/// Q1 decision: zero new deps, one policy DB, export = file copy).
///
/// Borrows the connection like [`crate::activation::ActivationStore`], so CLI
/// and MCP wiring can share one open DB. Schema is ensured on construction
/// (idempotent `CREATE TABLE IF NOT EXISTS`).
pub struct SqliteUsageSink<'a> {
    conn: &'a Connection,
}

impl<'a> SqliteUsageSink<'a> {
    /// Create a sink over an existing connection and ensure the schema exists.
    pub fn new(conn: &'a Connection) -> Result<Self> {
        init_schema(conn)?;
        Ok(Self { conn })
    }
}

impl UsageSink for SqliteUsageSink<'_> {
    fn record(&self, event: &UsageEvent) -> Result<()> {
        let ids = serde_json::to_string(&event.capability_ids)
            .map_err(|e| crate::error::PickerError::Usage(e.to_string()))?;
        self.conn.execute(
            "INSERT INTO usage_events
                (timestamp, session_id, event_type, source, capability_ids, task_digest, rationale)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                event.timestamp,
                event.session_id,
                event.event_type.as_str(),
                event.source.as_str(),
                ids,
                event.task_digest,
                event.rationale,
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_event() -> UsageEvent {
        UsageEvent {
            timestamp: "2026-12-23T18:00:00Z".to_string(),
            session_id: "s1".to_string(),
            event_type: EventType::Proposed,
            source: EventSource::Cli,
            capability_ids: vec!["skill:cargo-graph".to_string(), "tool:guard".to_string()],
            task_digest: Some("analyze the dependency graph".to_string()),
            rationale: Some(
                "rules brain: top 1 of 2 candidates (best 0.60); rules fired: cargo-graph"
                    .to_string(),
            ),
        }
    }

    #[test]
    fn sink_records_and_round_trips_event() {
        let conn = Connection::open_in_memory().unwrap();
        let sink = SqliteUsageSink::new(&conn).unwrap();
        sink.record(&sample_event()).unwrap();

        let (ts, session, etype, source, ids, digest, rationale): (
            String, String, String, String, String, Option<String>, Option<String>,
        ) = conn.query_row(
            "SELECT timestamp, session_id, event_type, source, capability_ids, task_digest, rationale
             FROM usage_events",
            [],
            |row| Ok((
                row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?,
                row.get(4)?, row.get(5)?, row.get(6)?,
            )),
        ).unwrap();

        assert_eq!(ts, "2026-12-23T18:00:00Z");
        assert_eq!(session, "s1");
        assert_eq!(etype, "proposed");
        assert_eq!(source, "cli");
        let parsed: Vec<String> = serde_json::from_str(&ids).unwrap();
        assert_eq!(parsed, vec!["skill:cargo-graph", "tool:guard"]);
        assert_eq!(digest.as_deref(), Some("analyze the dependency graph"));
        // Rationale is preserved verbatim — the rule-fire audit trail.
        assert!(rationale.unwrap().contains("rules fired: cargo-graph"));
    }

    #[test]
    fn schema_init_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        let _sink_a = SqliteUsageSink::new(&conn).unwrap();
        let _sink_b = SqliteUsageSink::new(&conn).unwrap();
        assert!(has_schema(&conn).unwrap());
    }

    #[test]
    fn has_schema_false_on_fresh_connection() {
        let conn = Connection::open_in_memory().unwrap();
        assert!(!has_schema(&conn).unwrap());
    }

    #[test]
    fn null_digest_and_rationale_round_trip() {
        let conn = Connection::open_in_memory().unwrap();
        let sink = SqliteUsageSink::new(&conn).unwrap();
        sink.record(&UsageEvent {
            timestamp: "2026-12-23T18:00:01Z".to_string(),
            session_id: "s1".to_string(),
            event_type: EventType::Activated,
            source: EventSource::Mcp,
            capability_ids: vec!["skill:cooking".to_string()],
            task_digest: None,
            rationale: None,
        })
        .unwrap();

        let (digest, rationale): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT task_digest, rationale FROM usage_events",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(digest.is_none());
        assert!(rationale.is_none());
    }

    #[test]
    fn event_type_and_source_storage_forms() {
        assert_eq!(EventType::Proposed.as_str(), "proposed");
        assert_eq!(EventType::Applied.as_str(), "applied");
        assert_eq!(EventType::Activated.as_str(), "activated");
        assert_eq!(EventType::Deactivated.as_str(), "deactivated");
        assert_eq!(EventSource::Cli.as_str(), "cli");
        assert_eq!(EventSource::Mcp.as_str(), "mcp");
        assert_eq!(EventSource::Runtime.as_str(), "runtime");
    }

    #[test]
    fn since_bound_window_excludes_old_events() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        // Stamp one event ten days ago, directly in SQL.
        conn.execute(
            "INSERT INTO usage_events (timestamp, session_id, event_type, source, capability_ids)
             VALUES (strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-10 days'), 's1', 'proposed', 'cli', '[]')",
            [],
        )
        .unwrap();

        let cutoff_5 = since_bound(&conn, 5).unwrap();
        let inside_5: i64 = conn
            .query_row(
                "SELECT count(*) FROM usage_events WHERE timestamp >= ?1",
                params![cutoff_5],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            inside_5, 0,
            "10-day-old event must fall outside a 5-day window"
        );

        let cutoff_30 = since_bound(&conn, 30).unwrap();
        let inside_30: i64 = conn
            .query_row(
                "SELECT count(*) FROM usage_events WHERE timestamp >= ?1",
                params![cutoff_30],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(inside_30, 1, "...and inside a 30-day window");

        // Fixed format → lexicographic order is chronological order: the
        // 30-day bound precedes the 5-day bound.
        assert!(cutoff_30 < cutoff_5);
        assert!(now_rfc3339(&conn).unwrap().ends_with('Z'));
    }
}
