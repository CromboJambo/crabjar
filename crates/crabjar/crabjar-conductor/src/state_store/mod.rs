//! SQLite-backed state store for conductor persistence.
//!
//! Provides durable storage for goals, tasks, workers, and decisions using embedded `SQLite`.
//! Schema migrations are handled automatically on open.

use std::path::Path;

// Submodules split by entity type (500 LoC rule)
pub mod artifacts;
pub mod board;
pub mod board_cursors;
pub mod decisions;
pub mod deployments;
pub mod goals;
pub mod supervisors;
pub mod tasks;
pub mod workers;

// Re-export public types for backward compatibility
pub use artifacts::{ArtifactStorage, ArtifactType, DeploymentArtifact};
pub use board::{BoardError, BoardMessage, BoardMessageStatus, BoardRole};
pub use decisions::{DecisionFrequency, DecisionRecord, PromotedRule};
pub use deployments::{DeploymentStatus, WorkerDeployment};
pub use goals::{Goal, GoalStatus};
pub use supervisors::SupervisorStatus;
pub use tasks::{Task, TaskStatus};
pub use workers::{Worker, WorkerStatus};

/// SQLite-backed persistent state store.
pub struct StateStore {
    db: rusqlite::Connection,
}

impl StateStore {
    /// Get a reference to the underlying database connection.
    pub fn db(&self) -> &rusqlite::Connection {
        &self.db
    }

    /// Open or create a state store at the given path.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, rusqlite::Error> {
        let db = rusqlite::Connection::open(path)?;

        // Run migrations
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS goals (
                id TEXT PRIMARY KEY,
                description TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'decomposed',
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY,
                goal_id TEXT NOT NULL REFERENCES goals(id),
                worker_id TEXT REFERENCES workers(id),
                command TEXT NOT NULL,
                dependencies TEXT NOT NULL DEFAULT '[]',
                status TEXT NOT NULL DEFAULT 'pending',
                result TEXT,
                required_capabilities TEXT NOT NULL DEFAULT '[]',
                trust_level_required INTEGER NOT NULL DEFAULT 0,
                resources_json TEXT NOT NULL DEFAULT '{}'
            );

            CREATE TABLE IF NOT EXISTS workers (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL UNIQUE,
                ssh_key TEXT,
                capabilities TEXT NOT NULL DEFAULT '[]',
                status TEXT NOT NULL DEFAULT 'online',
                trust_level INTEGER NOT NULL DEFAULT 0,
                successful_tasks INTEGER NOT NULL DEFAULT 0,
                failed_tasks INTEGER NOT NULL DEFAULT 0,
                last_heartbeat TEXT NOT NULL DEFAULT '',
                auth_token TEXT UNIQUE,
                token_expires_at TEXT
            );

            CREATE TABLE IF NOT EXISTS decisions (
                id TEXT PRIMARY KEY,
                observation_hash TEXT NOT NULL,
                criteria_file TEXT NOT NULL,
                chosen_option TEXT NOT NULL,
                confidence REAL NOT NULL,
                cache_hit INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_decisions_criteria ON decisions(criteria_file);
            CREATE INDEX IF NOT EXISTS idx_decisions_hash ON decisions(observation_hash);

            -- Promoted decision rules (JEV Phase 1 Milestone 3)
            CREATE TABLE IF NOT EXISTS decision_rules (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                pattern_id TEXT NOT NULL,
                criteria_file TEXT NOT NULL,
                recommended_option TEXT NOT NULL,
                avg_confidence REAL NOT NULL,
                occurrence_count INTEGER NOT NULL,
                promoted_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_decision_rules_criteria ON decision_rules(criteria_file);

            -- Worker deployments (SUPERVISOR-DEPLOYMENT-READINESS Phase 1)
            CREATE TABLE IF NOT EXISTS worker_deployments (
                id              TEXT PRIMARY KEY,
                supervisor_id   TEXT NOT NULL,
                task_spec       JSON NOT NULL,
                sandbox_id      TEXT,
                status          TEXT NOT NULL DEFAULT 'pending',
                outcome         JSON,
                created_at      TEXT NOT NULL,
                completed_at    TEXT,
                error           TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_deployments_supervisor ON worker_deployments(supervisor_id);
            CREATE INDEX IF NOT EXISTS idx_deployments_status ON worker_deployments(status);

            -- Supervisor readiness status (SUPERVISOR-DEPLOYMENT-READINESS Phase 2)
            CREATE TABLE IF NOT EXISTS supervisor_status (
                id              TEXT PRIMARY KEY,
                ready           BOOLEAN NOT NULL DEFAULT false,
                health          JSON,
                last_heartbeat  TEXT,
                active_deployments INTEGER NOT NULL DEFAULT 0
            );

            -- Deployment artifacts (artifact storage for deployment outputs)
            CREATE TABLE IF NOT EXISTS deployment_artifacts (
                id              TEXT PRIMARY KEY,
                deployment_id   TEXT NOT NULL REFERENCES worker_deployments(id),
                name            TEXT NOT NULL,
                type            TEXT NOT NULL,
                content_type    TEXT NOT NULL DEFAULT 'application/octet-stream',
                size            INTEGER NOT NULL DEFAULT 0,
                blob_data       BLOB,
                path            TEXT,
                created_at      TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_artifacts_deployment ON deployment_artifacts(deployment_id);

            -- Swarm board messages (SWARM-BOARD-SPEC Phase A)
            CREATE TABLE IF NOT EXISTS board_messages (
                id TEXT PRIMARY KEY,
                swarm_id TEXT NOT NULL,
                role TEXT NOT NULL,              -- 'coordinator' | 'worker' | 'verifier'
                sender_id TEXT NOT NULL,
                message TEXT NOT NULL,           -- ≤ 4000 chars (enforced at post site)
                timestamp TEXT NOT NULL,         -- RFC3339
                thread_id TEXT,                  -- optional reply-in-thread routing
                status TEXT NOT NULL DEFAULT 'active',  -- 'active' | 'signed_off' | 'stalled'
                recipients TEXT                  -- JSON array of explicit recipient names (Phase D.3, pi-swarm `to[]`); NULL = none
            );
            CREATE INDEX IF NOT EXISTS idx_board_swarm ON board_messages(swarm_id, timestamp);

            -- Swarm board read cursors (SWARM-BOARD-SPEC Phase D.1): per-member
            -- high-water mark over board_messages.rowid (exposed as BoardMessage.seq).
            CREATE TABLE IF NOT EXISTS board_cursors (
                swarm_id TEXT NOT NULL,
                member TEXT NOT NULL,
                last_seq INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL,         -- RFC3339
                PRIMARY KEY (swarm_id, member)
            );",
        )?;

        // Migration: explicit recipients column for board messages (idempotent;
        // joined CREATE TABLE after old DBs were created — Phase D.3).
        let _ = db.execute("ALTER TABLE board_messages ADD COLUMN recipients TEXT", []);

        // Migration: add resources_json column to existing tasks tables (idempotent)
        let _ = db.execute(
            "ALTER TABLE tasks ADD COLUMN resources_json TEXT NOT NULL DEFAULT '{}'",
            [],
        );

        // Migration: add resources_json column to existing workers tables (idempotent)
        let _ = db.execute(
            "ALTER TABLE workers ADD COLUMN resources_json TEXT NOT NULL DEFAULT '{}'",
            [],
        );

        // Migration: capability/trust columns for tasks (idempotent). These
        // joined CREATE TABLE after old DBs were created — without them, task
        // dispatch against a stale DB fails with "no column named ...".
        // (2026-12-24: ftw3's conductor hit exactly this during failover.)
        let _ = db.execute(
            "ALTER TABLE tasks ADD COLUMN required_capabilities TEXT NOT NULL DEFAULT '[]'",
            [],
        );
        let _ = db.execute(
            "ALTER TABLE tasks ADD COLUMN trust_level_required INTEGER NOT NULL DEFAULT 0",
            [],
        );

        // Migration: trust + auth-token columns for workers (idempotent).
        // NOTE: auth_token is added WITHOUT the UNIQUE constraint carried by
        // the fresh-CREATE TABLE definition — SQLite cannot ALTER-add a UNIQUE
        // column, and the constraint is not load-bearing at runtime. Fresh DBs
        // keep UNIQUE; migrated ones differ only in that constraint.
        let _ = db.execute(
            "ALTER TABLE workers ADD COLUMN trust_level INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = db.execute(
            "ALTER TABLE workers ADD COLUMN successful_tasks INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = db.execute(
            "ALTER TABLE workers ADD COLUMN failed_tasks INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = db.execute("ALTER TABLE workers ADD COLUMN auth_token TEXT", []);
        let _ = db.execute("ALTER TABLE workers ADD COLUMN token_expires_at TEXT", []);

        Ok(Self { db })
    }
}
