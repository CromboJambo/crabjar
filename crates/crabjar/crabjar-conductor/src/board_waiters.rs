//! Board waiter-side read model (SWARM-BOARD-SPEC Phase D.1/D.3/D.4/D.5):
//! unread mail, blocking wake waits, ack cursors, and stale-unread queries.
//!
//! pi-swarm parity for the monitor's board-activity signals: `waitersFor`
//! (who is blocked on whom) and the unread-staleness window that turns a
//! missed mention into a rewake candidate (`unreadMs`). Split from
//! [`BoardRouter`](crate::board_router::BoardRouter) per the 500 LoC gate;
//! same inherent-impl pattern as `state_store`'s per-entity files.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use crate::board_router::{BoardRouter, RoutedPost, WakeMode, WakeTarget, addressed_names};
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

// Waiter-side read model (moved from `board_router` per the 500 LoC gate):
// unread mail, blocking wake waits, and ack.
impl<'a> BoardRouter<'a> {
    /// Block until a new board post wakes `member`, or `timeout` elapses.
    ///
    /// pi-swarm's board wait (spec §4.1): members poll for activity addressed
    /// to them. Wake eligibility is inferred from content — stored messages
    /// carry no routing mode:
    /// - post mentions `@member` or lists them as a recipient → mention wake;
    /// - post is a thread reply and `member` is another participant → thread
    ///   wake (whole-thread, Phase D.4);
    /// - post has neither mentions nor a thread (broadcast) and isn't the
    ///   member's own → channel wake.
    ///
    /// Returns the first waking post (oldest first) with its full routing, or
    /// `None` on timeout. Blocking: HTTP callers wrap in `spawn_blocking`
    /// with a server-side timeout cap.
    pub fn wait_for_wake(
        &self,
        swarm_id: &str,
        member: &str,
        timeout: Duration,
        poll_interval: Duration,
    ) -> Result<Option<RoutedPost>, BoardError> {
        let deadline = Instant::now() + timeout;
        let mut seen: HashSet<String> = self
            .store
            .all_messages(swarm_id)?
            .into_iter()
            .map(|m| m.id)
            .collect();

        loop {
            // Materialize before mutating `seen` (filter borrows it).
            let fresh: Vec<BoardMessage> = self
                .store
                .all_messages(swarm_id)?
                .into_iter()
                .filter(|m| !seen.contains(&m.id))
                .collect();

            for msg in fresh {
                seen.insert(msg.id.clone());
                if let Some(mode) = self.wake_eligibility(&msg, member)? {
                    let mut wakes = self.route(&msg, mode)?;
                    // Contract: `Some` implies the waiting member is in `wakes`.
                    // Channel routing bootstraps membership from senders, so a
                    // member waiting without having posted yet would be missing.
                    if !wakes.iter().any(|w| w.member == member) {
                        wakes.push(WakeTarget {
                            worker_id: self.resolve_worker(member),
                            member: member.to_string(),
                            mode,
                        });
                    }
                    return Ok(Some(RoutedPost {
                        message: msg,
                        wakes,
                    }));
                }
            }

            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(poll_interval);
        }
    }

    /// Messages addressed to `member` that they have not read yet (Phase D.1).
    ///
    /// pi-swarm parity: unread = posts addressed to a member after its
    /// persistent read cursor. "Addressed" = the post @mentions the member or
    /// lists them as an explicit recipient (Phase D.3) — broadcasts and posts
    /// aimed at others are wake candidates, not unread mail. The cursor is per
    /// (swarm, member) and survives restarts.
    pub fn unread_for(
        &self,
        swarm_id: &str,
        member: &str,
    ) -> Result<Vec<BoardMessage>, BoardError> {
        let cursor = self.store.board_cursor(swarm_id, member)?;
        let fresh = self.store.messages_since(swarm_id, cursor)?;
        Ok(fresh
            .into_iter()
            .filter(|m| addressed_names(m).iter().any(|name| name == member))
            .collect())
    }

    /// Ack everything currently on the board for `member` (pi-swarm `markRead`
    /// at the latest seq). Returns the new cursor.
    pub fn mark_read(&self, swarm_id: &str, member: &str) -> Result<i64, BoardError> {
        let through = self.store.swarm_max_seq(swarm_id)?;
        self.store.mark_board_read(swarm_id, member, through)?;
        Ok(through)
    }

    /// Infer whether `msg` should wake `member` (content-addressed routing).
    fn wake_eligibility(
        &self,
        msg: &BoardMessage,
        member: &str,
    ) -> Result<Option<WakeMode>, BoardError> {
        let addressed = addressed_names(msg);
        if addressed.iter().any(|m| m == member) {
            return Ok(Some(WakeMode::Mention));
        }
        if !addressed.is_empty() {
            return Ok(None); // addressed to other members — not this one's wake
        }
        if let Some(thread_id) = &msg.thread_id {
            let thread = self.store.thread_messages(&msg.swarm_id, thread_id)?;
            // Whole-thread eligibility (Phase D.4): any participant but the
            // sender wakes on a new thread post, not just the latest sender.
            return Ok(
                if thread
                    .iter()
                    .any(|m| m.id != msg.id && m.sender_id == member)
                {
                    Some(WakeMode::Thread)
                } else {
                    None
                },
            );
        }
        // Broadcast: untargeted post by someone else wakes the member.
        if msg.sender_id != member {
            return Ok(Some(WakeMode::Channel));
        }
        Ok(None)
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
