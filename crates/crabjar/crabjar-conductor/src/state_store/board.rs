//! Swarm board layer — pi-swarm protocol shared state for agent coordination.
//!
//! The board is the shared state agents read/write to coordinate. Messages are
//! scoped to a `swarm_id` and carry role/sender metadata for routing.

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::StateStore;

/// Max characters per board post (pi-swarm `maxLen` parity, spec §2.2).
pub const BOARD_MAX_POST_LEN: usize = 4000;

/// Errors from board operations.
#[derive(Debug, thiserror::Error)]
pub enum BoardError {
    #[error("board message exceeds max length of {max_len} chars (got {len})")]
    MessageTooLong { len: usize, max_len: usize },
    #[error("post rejected: minimum gap not met ({retry_after_secs}s remaining)")]
    PostTooSoon { retry_after_secs: u64 },
    #[error("post rejected: sender reached the per-run post budget ({limit})")]
    MaxPostsExceeded { limit: usize },
    #[error(transparent)]
    Db(#[from] rusqlite::Error),
}

/// Agent role in the swarm: coordinator, worker, or verifier.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum BoardRole {
    Coordinator,
    Worker,
    Verifier,
}

impl BoardRole {
    fn as_str(self) -> &'static str {
        match self {
            BoardRole::Coordinator => "coordinator",
            BoardRole::Worker => "worker",
            BoardRole::Verifier => "verifier",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "coordinator" => BoardRole::Coordinator,
            "verifier" => BoardRole::Verifier,
            // Unknown roles (including "worker") default to Worker — defensive
            // parse for DB values this store itself wrote.
            _ => BoardRole::Worker,
        }
    }

    /// Only the verifier may sign off a run (spec §4.4 `swarm_finish` gate).
    #[must_use]
    pub fn can_sign_off(self) -> bool {
        matches!(self, BoardRole::Verifier)
    }
}

/// Status of a board message: `active` (in-flight), `signed_off` (verifier approved), `stalled` (no heartbeat).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum BoardMessageStatus {
    Active,
    SignedOff,
    Stalled,
}

impl BoardMessageStatus {
    fn as_str(self) -> &'static str {
        match self {
            BoardMessageStatus::Active => "active",
            BoardMessageStatus::SignedOff => "signed_off",
            BoardMessageStatus::Stalled => "stalled",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "signed_off" => BoardMessageStatus::SignedOff,
            "stalled" => BoardMessageStatus::Stalled,
            _ => BoardMessageStatus::Active,
        }
    }
}

/// A message on the swarm board — the shared state agents read/write to coordinate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardMessage {
    pub id: String,
    pub swarm_id: String,
    pub role: BoardRole,
    pub sender_id: String,
    pub message: String,
    pub timestamp: String,
    pub thread_id: Option<String>,
    pub status: BoardMessageStatus,
    /// Explicit recipients (pi-swarm `to[]`, Phase D.3) — addressed without
    /// @mentioning in text. Empty when the post carries none.
    pub recipients: Vec<String>,
    /// Monotonic insertion sequence (`board_messages.rowid`), exposed as the
    /// read-cursor key (Phase D.1). Per-table, not per-swarm — filtered per
    /// swarm at query time, so gaps between swarms are fine.
    pub seq: i64,
}

pub(super) fn row_to_board_message(row: &Row<'_>) -> rusqlite::Result<BoardMessage> {
    let thread_id: Option<String> = row.get(6)?;

    Ok(BoardMessage {
        id: row.get(0)?,
        swarm_id: row.get(1)?,
        role: BoardRole::from_str(&row.get::<_, String>(2)?),
        sender_id: row.get(3)?,
        message: row.get(4)?,
        timestamp: row.get(5)?,
        thread_id,
        status: BoardMessageStatus::from_str(&row.get::<_, String>(7)?),
        recipients: row
            .get::<_, Option<String>>(8)?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default(),
        seq: row.get(9)?,
    })
}

// ─── Board operations ──────────────────────────────────────────────

impl StateStore {
    /// Post a message to the swarm board.
    pub fn post_message(
        &self,
        swarm_id: &str,
        role: BoardRole,
        sender_id: &str,
        message: &str,
        thread_id: Option<&str>,
    ) -> Result<BoardMessage, BoardError> {
        self.post_message_with_recipients(swarm_id, role, sender_id, message, &[], thread_id)
    }

    /// Post a message with explicit recipients (pi-swarm `to[]`, Phase D.3):
    /// addressed without @mentioning in text; stored as a JSON array column.
    pub fn post_message_with_recipients(
        &self,
        swarm_id: &str,
        role: BoardRole,
        sender_id: &str,
        message: &str,
        recipients: &[String],
        thread_id: Option<&str>,
    ) -> Result<BoardMessage, BoardError> {
        if message.chars().count() > BOARD_MAX_POST_LEN {
            return Err(BoardError::MessageTooLong {
                len: message.chars().count(),
                max_len: BOARD_MAX_POST_LEN,
            });
        }

        let recipients_json = if recipients.is_empty() {
            None
        } else {
            serde_json::to_string(recipients).ok()
        };

        let mut msg = BoardMessage {
            id: Uuid::new_v4().to_string(),
            swarm_id: swarm_id.to_string(),
            role,
            sender_id: sender_id.to_string(),
            message: message.to_string(),
            timestamp: Utc::now().to_rfc3339(),
            thread_id: thread_id.map(String::from),
            status: BoardMessageStatus::Active,
            recipients: recipients.to_vec(),
            seq: 0,
        };

        self.db.execute(
            "INSERT INTO board_messages (id, swarm_id, role, sender_id, message, timestamp, thread_id, status, recipients) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                msg.id,
                msg.swarm_id,
                msg.role.as_str(),
                msg.sender_id,
                msg.message,
                msg.timestamp,
                msg.thread_id,
                msg.status.as_str(),
                recipients_json,
            ],
        )?;

        msg.seq = self.db.last_insert_rowid();
        Ok(msg)
    }

    /// Read recent board messages for a swarm (most recent first).
    pub fn read_board(
        &self,
        swarm_id: &str,
        limit: usize,
    ) -> Result<Vec<BoardMessage>, BoardError> {
        let mut stmt = self.db.prepare(
            "SELECT id, swarm_id, role, sender_id, message, timestamp, thread_id, status, recipients, rowid FROM board_messages WHERE swarm_id = ? ORDER BY timestamp DESC, rowid DESC LIMIT ?",
        )?;
        let rows = stmt.query_map(params![swarm_id, limit], row_to_board_message)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(BoardError::Db)
    }

    /// Poll the board for verifier sign-off (`swarm_wait`).
    /// Returns the verifier message if one exists with `signed_off` status.
    pub fn swarm_wait(&self, swarm_id: &str) -> Result<Option<BoardMessage>, BoardError> {
        self.db
            .query_row(
                "SELECT id, swarm_id, role, sender_id, message, timestamp, thread_id, status, recipients, rowid FROM board_messages WHERE swarm_id = ? AND role = 'verifier' AND status = 'signed_off' ORDER BY timestamp DESC, rowid DESC LIMIT 1",
                params![swarm_id],
                row_to_board_message,
            )
            .optional()
            .map_err(BoardError::Db)
    }

    /// Mark a board message as stalled (worker hasn't heartbeat in time).
    pub fn mark_stalled(&self, msg_id: &str) -> Result<(), BoardError> {
        self.db.execute(
            "UPDATE board_messages SET status = ? WHERE id = ?",
            params![BoardMessageStatus::Stalled.as_str(), msg_id],
        )?;
        Ok(())
    }

    /// Mark a board message as signed off (verifier approved the run).
    pub fn mark_signed_off(&self, msg_id: &str) -> Result<(), BoardError> {
        self.db.execute(
            "UPDATE board_messages SET status = ? WHERE id = ?",
            params![BoardMessageStatus::SignedOff.as_str(), msg_id],
        )?;
        Ok(())
    }

    /// Sign off a verifier's board message (spec §4.4 gate), enforcing the
    /// role+status guard atomically in SQL: only an `active` message from a
    /// `verifier` on this swarm qualifies. Anything else — a worker/coordinator
    /// message, an already-signed-off or stalled message, or the wrong swarm —
    /// affects zero rows and returns `false`. This is the gate `swarm_finish`
    /// requires (via [`StateStore::swarm_wait`]) before releasing resources.
    pub fn sign_off_message(&self, swarm_id: &str, msg_id: &str) -> Result<bool, BoardError> {
        let changed = self.db.execute(
            "UPDATE board_messages SET status = ? \
             WHERE id = ? AND swarm_id = ? AND role = 'verifier' AND status = 'active'",
            params![BoardMessageStatus::SignedOff.as_str(), msg_id, swarm_id],
        )?;
        Ok(changed > 0)
    }

    /// Count active messages for a swarm (for stall detection / monitoring).
    pub fn active_message_count(&self, swarm_id: &str) -> Result<usize, BoardError> {
        let count: usize = self.db.query_row(
            "SELECT COUNT(*) FROM board_messages WHERE swarm_id = ? AND status = 'active'",
            params![swarm_id],
            |r| r.get(0),
        )?;
        Ok(count)
    }

    /// All messages in a thread, oldest first (thread-mode wake routing).
    pub fn thread_messages(
        &self,
        swarm_id: &str,
        thread_id: &str,
    ) -> Result<Vec<BoardMessage>, BoardError> {
        let mut stmt = self.db.prepare(
            "SELECT id, swarm_id, role, sender_id, message, timestamp, thread_id, status, recipients, rowid FROM board_messages WHERE swarm_id = ? AND thread_id = ? ORDER BY timestamp ASC, rowid ASC",
        )?;
        let rows = stmt.query_map(params![swarm_id, thread_id], row_to_board_message)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(BoardError::Db)
    }

    /// Distinct sender ids that have posted to a swarm (channel-mode membership bootstrap).
    pub fn distinct_senders(&self, swarm_id: &str) -> Result<Vec<String>, BoardError> {
        let mut stmt = self.db.prepare(
            "SELECT DISTINCT sender_id FROM board_messages WHERE swarm_id = ? ORDER BY sender_id ASC",
        )?;
        let rows = stmt.query_map(params![swarm_id], |r| r.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(BoardError::Db)
    }

    /// All messages for a swarm, oldest first (stall monitor scans).
    pub fn all_messages(&self, swarm_id: &str) -> Result<Vec<BoardMessage>, BoardError> {
        let mut stmt = self.db.prepare(
            "SELECT id, swarm_id, role, sender_id, message, timestamp, thread_id, status, recipients, rowid FROM board_messages WHERE swarm_id = ? ORDER BY timestamp ASC, rowid ASC",
        )?;
        let rows = stmt.query_map(params![swarm_id], row_to_board_message)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(BoardError::Db)
    }

    /// Clear a stalled flag (member woken — heartbeat resumed).
    pub fn mark_active(&self, msg_id: &str) -> Result<(), BoardError> {
        self.db.execute(
            "UPDATE board_messages SET status = ? WHERE id = ?",
            params![BoardMessageStatus::Active.as_str(), msg_id],
        )?;
        Ok(())
    }

    /// Latest message per distinct sender on a swarm board (waiter detection,
    /// Phase D.5 — pi-swarm `waitersFor` input). One row per sender.
    pub fn latest_messages(&self, swarm_id: &str) -> Result<Vec<BoardMessage>, BoardError> {
        let mut stmt = self.db.prepare(
            "SELECT id, swarm_id, role, sender_id, message, timestamp, thread_id, status, recipients, rowid \
             FROM board_messages bm \
             WHERE swarm_id = ? AND rowid = ( \
               SELECT MAX(rowid) FROM board_messages \
               WHERE swarm_id = bm.swarm_id AND sender_id = bm.sender_id) \
             ORDER BY sender_id ASC",
        )?;
        let rows = stmt.query_map(params![swarm_id], row_to_board_message)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(BoardError::Db)
    }

    /// Pacing stats for one sender on a swarm board: total post count and the
    /// timestamp of their most recent post (pi-swarm `minPostGapS`/`maxPosts`,
    /// spec §2.2). The routing layer enforces the limits; this is the query.
    pub fn sender_pacing_stats(
        &self,
        swarm_id: &str,
        sender_id: &str,
    ) -> Result<(usize, Option<DateTime<Utc>>), BoardError> {
        let (count, last): (i64, Option<String>) = self.db.query_row(
            "SELECT COUNT(*), MAX(timestamp) FROM board_messages WHERE swarm_id = ? AND sender_id = ?",
            params![swarm_id, sender_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let last = last
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .map(|d| d.with_timezone(&Utc));
        Ok((usize::try_from(count).unwrap_or(usize::MAX), last))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn test_store() -> (StateStore, tempfile::TempDir) {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.db");
        let store = StateStore::open(&path).unwrap();
        (store, dir)
    }

    #[test]
    fn post_message_lifecycle() {
        let (store, _dir) = test_store();
        let msg = store
            .post_message(
                "swarm-001",
                BoardRole::Coordinator,
                "worker-1",
                "Starting task",
                Some("thread-1"),
            )
            .unwrap();
        assert_eq!(msg.role, BoardRole::Coordinator);
        assert_eq!(msg.status, BoardMessageStatus::Active);
        assert_eq!(msg.swarm_id, "swarm-001");
        assert_eq!(msg.thread_id, Some("thread-1".to_string()));
    }

    #[test]
    fn read_board_returns_messages() {
        let (store, _dir) = test_store();
        store
            .post_message("swarm-001", BoardRole::Worker, "worker-2", "Msg 1", None)
            .unwrap();
        store
            .post_message("swarm-001", BoardRole::Worker, "worker-2", "Msg 2", None)
            .unwrap();
        let msgs = store.read_board("swarm-001", 10).unwrap();
        assert_eq!(msgs.len(), 2);
    }

    #[test]
    fn swarm_wait_finds_verifier_signoff() {
        let (store, _dir) = test_store();
        let msg = store
            .post_message(
                "swarm-001",
                BoardRole::Verifier,
                "verifier-1",
                "Approved",
                None,
            )
            .unwrap();
        store.mark_signed_off(&msg.id).unwrap();
        let result = store.swarm_wait("swarm-001").unwrap();
        assert!(result.is_some());
        let verified = result.unwrap();
        assert_eq!(verified.status, BoardMessageStatus::SignedOff);
        assert_eq!(verified.role, BoardRole::Verifier);
    }

    #[test]
    fn mark_stalled_updates_status() {
        let (store, _dir) = test_store();
        let msg = store
            .post_message("swarm-001", BoardRole::Worker, "worker-3", "Working", None)
            .unwrap();
        store.mark_stalled(&msg.id).unwrap();
        let msgs = store.read_board("swarm-001", 10).unwrap();
        assert_eq!(msgs[0].status, BoardMessageStatus::Stalled);
    }

    #[test]
    fn swarm_wait_returns_none_without_signoff() {
        let (store, _dir) = test_store();
        store
            .post_message(
                "swarm-001",
                BoardRole::Worker,
                "worker-4",
                "Still working",
                None,
            )
            .unwrap();
        let result = store.swarm_wait("swarm-001").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn post_rejects_oversized_message() {
        let (store, _dir) = test_store();
        let oversized = "x".repeat(BOARD_MAX_POST_LEN + 1);
        let err = store
            .post_message("swarm-001", BoardRole::Worker, "worker-6", &oversized, None)
            .unwrap_err();
        assert!(matches!(err, BoardError::MessageTooLong { .. }));

        // Exactly at the limit is fine
        let ok = "x".repeat(BOARD_MAX_POST_LEN);
        assert!(
            store
                .post_message("swarm-001", BoardRole::Worker, "worker-6", &ok, None)
                .is_ok()
        );
    }

    #[test]
    fn active_message_count_tracks_active() {
        let (store, _dir) = test_store();
        store
            .post_message("swarm-001", BoardRole::Worker, "worker-5", "Msg A", None)
            .unwrap();
        store
            .post_message("swarm-001", BoardRole::Worker, "worker-5", "Msg B", None)
            .unwrap();
        let count = store.active_message_count("swarm-001").unwrap();
        assert_eq!(count, 2);

        // Mark one as stalled — count drops to 1
        let msgs = store.read_board("swarm-001", 10).unwrap();
        store.mark_stalled(&msgs[0].id).unwrap();
        let count_after = store.active_message_count("swarm-001").unwrap();
        assert_eq!(count_after, 1);
    }

    #[test]
    fn sign_off_message_enforces_verifier_active_gate() {
        let (store, _dir) = test_store();

        // A worker message can never be signed off.
        let wmsg = store
            .post_message("s1", BoardRole::Worker, "worker-1", "progress", None)
            .unwrap();
        assert!(!store.sign_off_message("s1", &wmsg.id).unwrap());

        // An active verifier message can — exactly once.
        let vmsg = store
            .post_message("s1", BoardRole::Verifier, "verifier-1", "approved", None)
            .unwrap();
        assert!(store.sign_off_message("s1", &vmsg.id).unwrap());
        // Re-sign-off is a no-op (no longer `active`).
        assert!(!store.sign_off_message("s1", &vmsg.id).unwrap());

        // Wrong swarm never matches.
        let vmsg2 = store
            .post_message("s2", BoardRole::Verifier, "verifier-1", "ok", None)
            .unwrap();
        assert!(!store.sign_off_message("s1", &vmsg2.id).unwrap());

        // The gate `swarm_finish` reads now resolves for s1 (and only s1).
        assert!(store.swarm_wait("s1").unwrap().is_some());
        assert!(store.swarm_wait("s2").unwrap().is_none());
    }
}
