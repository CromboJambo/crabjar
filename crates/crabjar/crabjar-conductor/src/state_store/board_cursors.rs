//! Swarm board read cursors — persistent per-member unread tracking
//! (SWARM-BOARD-SPEC Phase D.1, pi-swarm parity).
//!
//! pi-swarm keeps a per-member read cursor over the board sequence and an
//! unread set; posting never advances the author's own cursor, and the monitor
//! retries wakes for parked members whose mentions went unread. The cursor key
//! is `board_messages.rowid`, exposed to clients as [`BoardMessage::seq`] —
//! monotonic across the table, filtered per swarm at query time, so it is a
//! valid high-water mark even with gaps between swarms.

use chrono::Utc;
use rusqlite::{OptionalExtension, params};

use super::board::BoardError;
use super::{BoardMessage, StateStore};

impl StateStore {
    /// Advance a member's read cursor to `through_seq` (a [`BoardMessage::seq`]).
    ///
    /// Monotonic: an older `through_seq` never moves the cursor backwards
    /// (pi-swarm `markRead` — `Math.max`). No row is created for seq 0.
    pub fn mark_board_read(
        &self,
        swarm_id: &str,
        member: &str,
        through_seq: i64,
    ) -> Result<(), BoardError> {
        if through_seq <= 0 {
            return Ok(());
        }
        self.db.execute(
            "INSERT INTO board_cursors (swarm_id, member, last_seq, updated_at) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT(swarm_id, member) DO UPDATE SET \
               last_seq = MAX(last_seq, excluded.last_seq), \
               updated_at = excluded.updated_at",
            params![swarm_id, member, through_seq, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    /// A member's read cursor for a swarm (0 if never read).
    pub fn board_cursor(&self, swarm_id: &str, member: &str) -> Result<i64, BoardError> {
        let cursor: Option<i64> = self
            .db
            .query_row(
                "SELECT last_seq FROM board_cursors WHERE swarm_id = ? AND member = ?",
                params![swarm_id, member],
                |r| r.get(0),
            )
            .optional()?;
        Ok(cursor.unwrap_or(0))
    }

    /// Board messages newer than `after_seq`, oldest first (unread scans).
    pub fn messages_since(
        &self,
        swarm_id: &str,
        after_seq: i64,
    ) -> Result<Vec<BoardMessage>, BoardError> {
        let mut stmt = self.db.prepare(
            "SELECT id, swarm_id, role, sender_id, message, timestamp, thread_id, status, recipients, rowid \
             FROM board_messages WHERE swarm_id = ? AND rowid > ? ORDER BY rowid ASC",
        )?;
        let rows = stmt.query_map(
            params![swarm_id, after_seq],
            super::board::row_to_board_message,
        )?;
        rows.collect::<Result<Vec<_>, _>>().map_err(BoardError::Db)
    }

    /// Highest sequence on a swarm board (0 if empty) — the "ack everything"
    /// target for [`StateStore::mark_board_read`].
    pub fn swarm_max_seq(&self, swarm_id: &str) -> Result<i64, BoardError> {
        let max: i64 = self.db.query_row(
            "SELECT COALESCE(MAX(rowid), 0) FROM board_messages WHERE swarm_id = ?",
            params![swarm_id],
            |r| r.get(0),
        )?;
        Ok(max)
    }
}

#[cfg(test)]
mod tests {
    use crate::state_store::{BoardRole, StateStore};
    use tempfile::tempdir;

    fn test_store() -> (StateStore, tempfile::TempDir) {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.db");
        let store = StateStore::open(&path).unwrap();
        (store, dir)
    }

    #[test]
    fn cursor_defaults_to_zero() {
        let (store, _dir) = test_store();
        assert_eq!(store.board_cursor("s1", "worker-1").unwrap(), 0);
    }

    #[test]
    fn mark_read_advances_and_never_regresses() {
        let (store, _dir) = test_store();
        let m1 = store
            .post_message("s1", BoardRole::Worker, "w1", "one", None)
            .unwrap();
        let m2 = store
            .post_message("s1", BoardRole::Worker, "w1", "two", None)
            .unwrap();

        store.mark_board_read("s1", "worker-1", m2.seq).unwrap();
        assert_eq!(store.board_cursor("s1", "worker-1").unwrap(), m2.seq);

        // An older ack never moves the cursor backwards.
        store.mark_board_read("s1", "worker-1", m1.seq).unwrap();
        assert_eq!(store.board_cursor("s1", "worker-1").unwrap(), m2.seq);

        // Seq 0 is a no-op (no row created for a never-read member).
        store.mark_board_read("s1", "worker-2", 0).unwrap();
        assert_eq!(store.board_cursor("s1", "worker-2").unwrap(), 0);
    }

    #[test]
    fn messages_since_returns_newer_oldest_first() {
        let (store, _dir) = test_store();
        let m1 = store
            .post_message("s1", BoardRole::Worker, "w1", "one", None)
            .unwrap();
        store
            .post_message("s1", BoardRole::Worker, "w1", "two", None)
            .unwrap();
        let m3 = store
            .post_message("s1", BoardRole::Worker, "w1", "three", None)
            .unwrap();

        let fresh = store.messages_since("s1", m1.seq).unwrap();
        assert_eq!(fresh.len(), 2);
        assert_eq!(fresh[0].message, "two");
        assert_eq!(fresh[1].id, m3.id);

        // Other swarms never leak in.
        store
            .post_message("s2", BoardRole::Worker, "w1", "other", None)
            .unwrap();
        let fresh = store.messages_since("s1", 0).unwrap();
        assert_eq!(fresh.len(), 3);
    }

    #[test]
    fn swarm_max_seq_tracks_board() {
        let (store, _dir) = test_store();
        assert_eq!(store.swarm_max_seq("s1").unwrap(), 0);
        let m = store
            .post_message("s1", BoardRole::Worker, "w1", "one", None)
            .unwrap();
        assert_eq!(store.swarm_max_seq("s1").unwrap(), m.seq);
    }

    #[test]
    fn cursors_persist_across_reopen() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.db");
        let seq;
        {
            let store = StateStore::open(&path).unwrap();
            let m = store
                .post_message("s1", BoardRole::Worker, "w1", "one", None)
                .unwrap();
            store.mark_board_read("s1", "worker-1", m.seq).unwrap();
            seq = m.seq;
        }
        let store = StateStore::open(&path).unwrap();
        assert_eq!(store.board_cursor("s1", "worker-1").unwrap(), seq);
    }
}
