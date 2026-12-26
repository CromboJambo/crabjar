//! Board waiter + stale-unread queries (SWARM-BOARD-SPEC Phase D.5).
//!
//! pi-swarm parity for the monitor's board-activity signals: `waitersFor`
//! (who is blocked on whom) and the unread-staleness window that turns a
//! missed mention into a rewake candidate (`unreadMs`). Split from
//! [`BoardRouter`](crate::board_router::BoardRouter) per the 500 LoC gate;
//! same inherent-impl pattern as `state_store`'s per-entity files.

use chrono::{DateTime, Utc};

use crate::board_router::BoardRouter;
use crate::state_store::{BoardError, BoardMessage};

impl<'a> BoardRouter<'a> {
    /// Members waiting on `member`: members whose *latest* board post @mentions
    /// them. pi-swarm `waitersFor` — the blocked-on-whom signal that turns
    /// board silence into a stall.
    pub fn waiters_for(&self, swarm_id: &str, member: &str) -> Result<Vec<String>, BoardError> {
        Ok(self
            .store
            .latest_messages(swarm_id)?
            .iter()
            .filter(|m| m.sender_id != member)
            .filter(|m| {
                super::board_router::parse_mentions(&m.message)
                    .iter()
                    .any(|n| n == member)
            })
            .map(|m| m.sender_id.clone())
            .collect())
    }

    /// Unread posts addressed to `member` older than `max_age_secs` — rewake
    /// candidates (pi-swarm `unreadMs`: a mention unread too long gets its wake
    /// retried). Unparseable timestamps are skipped (defensive; the store writes
    /// RFC3339).
    pub fn stale_unread(
        &self,
        swarm_id: &str,
        member: &str,
        max_age_secs: u64,
    ) -> Result<Vec<BoardMessage>, BoardError> {
        let now = Utc::now();
        let limit = i64::try_from(max_age_secs).unwrap_or(i64::MAX);
        Ok(self
            .unread_for(swarm_id, member)?
            .into_iter()
            .filter(|m| {
                DateTime::parse_from_rfc3339(&m.timestamp)
                    .ok()
                    .is_some_and(|ts| {
                        now.signed_duration_since(ts.with_timezone(&Utc))
                            .num_seconds()
                            >= limit
                    })
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use crate::board_router::BoardRouter;
    use crate::state_store::{BoardRole, StateStore};
    use tempfile::tempdir;

    fn test_store() -> (StateStore, tempfile::TempDir) {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.db");
        let store = StateStore::open(&path).unwrap();
        (store, dir)
    }

    #[test]
    fn waiters_reflect_latest_post_per_sender() {
        let (store, _dir) = test_store();
        let router = BoardRouter::new(&store);

        store
            .post_message(
                "s1",
                BoardRole::Coordinator,
                "coord",
                "@worker-1 need your output",
                None,
            )
            .unwrap();
        assert_eq!(router.waiters_for("s1", "worker-1").unwrap(), vec!["coord"]);

        // coord posts again without the mention → no longer waiting.
        store
            .post_message(
                "s1",
                BoardRole::Coordinator,
                "coord",
                "status update for everyone",
                None,
            )
            .unwrap();
        assert!(router.waiters_for("s1", "worker-1").unwrap().is_empty());

        // A member is never their own waiter.
        store
            .post_message(
                "s1",
                BoardRole::Worker,
                "worker-1",
                "@worker-1 reminder to self",
                None,
            )
            .unwrap();
        assert!(router.waiters_for("s1", "worker-1").unwrap().is_empty());

        // Mentions inside code do not create waiters (Phase D.2 parity).
        store
            .post_message(
                "s1",
                BoardRole::Worker,
                "worker-2",
                "```\n@worker-1\n```",
                None,
            )
            .unwrap();
        assert!(router.waiters_for("s1", "worker-1").unwrap().is_empty());
    }

    #[test]
    fn stale_unread_respects_threshold_and_cursor() {
        let (store, _dir) = test_store();
        let router = BoardRouter::new(&store);

        store
            .post_message(
                "s1",
                BoardRole::Coordinator,
                "coord",
                "@worker-1 ping",
                None,
            )
            .unwrap();

        // Threshold 0: everything unread is stale.
        assert_eq!(router.stale_unread("s1", "worker-1", 0).unwrap().len(), 1);
        // Huge threshold: nothing is stale yet.
        assert!(
            router
                .stale_unread("s1", "worker-1", u64::MAX)
                .unwrap()
                .is_empty()
        );

        // Ack clears unread entirely — stale set follows the cursor.
        router.mark_read("s1", "worker-1").unwrap();
        assert!(router.stale_unread("s1", "worker-1", 0).unwrap().is_empty());
    }
}
