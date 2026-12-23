//! Swarm board wake routing (SWARM-BOARD-SPEC §2.3, Phase B).
//!
//! A *wake* is the routing decision "this board post should re-activate these
//! members". The router never executes work itself — it resolves targets from
//! the board state and hands them to the conductor layer, which maps them onto
//! `assign_task` / heartbeat wakes (spec §2.3).
//!
//! # Scoping convention
//!
//! A swarm run is scoped by its goal: `swarm_id ≡ goal.id`, so a swarm's work
//! plan is `StateStore::list_tasks_for_goal(swarm_id)` and board messages for
//! the run are `read_board(swarm_id, ..)`. This keeps the board FK-free against
//! `tasks` while preserving the join path (spec §3).
//!
//! # Wake modes (spec §2.3)
//!
//! - [`WakeMode::Mention`] — parse `@name` tokens from the post text; wake each
//!   mentioned member (pi-swarm default). Mentions resolve against registered
//!   workers by name; unresolved names still yield a wake target (board members
//!   need not be fleet workers).
//! - [`WakeMode::Thread`] — reply-in-thread: wake the sender of the most recent
//!   *other* message in the same thread.
//! - [`WakeMode::Channel`] — broadcast: wake every distinct sender on the board
//!   for this swarm except the poster. Membership bootstraps from board history
//!   (no membership table in Phase B).

use crate::state_store::{BoardError, BoardMessage, BoardRole, StateStore};

/// How a board post resolves to wake targets (spec §2.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeMode {
    /// Route to `@mentioned` members parsed from the post text.
    Mention,
    /// Route to the sender of the parent post in the same thread.
    Thread,
    /// Broadcast to all members who have posted to this swarm.
    Channel,
}

/// A resolved wake target: a member the conductor should re-activate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeTarget {
    /// Member identifier as it appears on the board (sender id or @mention name).
    pub member: String,
    /// Resolved fleet worker id, if the member matches a registered worker.
    pub worker_id: Option<String>,
    /// Which routing mode produced this target.
    pub mode: WakeMode,
}

/// A board post plus its computed wake targets.
#[derive(Debug, Clone)]
pub struct RoutedPost {
    /// The appended board message.
    pub message: BoardMessage,
    /// Members to wake as a result of this post.
    pub wakes: Vec<WakeTarget>,
}

/// Parse `@mention` tokens from post text.
///
/// A mention is `@` followed by `[A-Za-z0-9_-]+`, where the `@` sits at the
/// start of a whitespace-delimited token — so `email@host` does not parse as a
/// mention. Trailing sentence punctuation (`.,;:!?)`) is stripped from tokens
/// first, so `@bob,` and `(@bob)` still resolve. Duplicates are removed, first
/// occurrence wins.
#[must_use]
pub fn parse_mentions(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let Some(rest) = word.strip_prefix('@') else {
            continue;
        };
        let rest = rest.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
        if rest.is_empty()
            || !rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            continue;
        }
        let name = rest.to_string();
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// Board wake router over a [`StateStore`].
pub struct BoardRouter<'a> {
    store: &'a StateStore,
}

impl<'a> BoardRouter<'a> {
    #[must_use]
    pub fn new(store: &'a StateStore) -> Self {
        Self { store }
    }

    /// Append a message to the board and compute its wake targets in one step.
    pub fn post_and_route(
        &self,
        swarm_id: &str,
        role: BoardRole,
        sender_id: &str,
        message: &str,
        thread_id: Option<&str>,
        mode: WakeMode,
    ) -> Result<RoutedPost, BoardError> {
        let msg = self
            .store
            .post_message(swarm_id, role, sender_id, message, thread_id)?;
        let wakes = self.route(&msg, mode)?;
        Ok(RoutedPost {
            message: msg,
            wakes,
        })
    }

    /// Resolve wake targets for an already-posted message under the given mode.
    pub fn route(&self, msg: &BoardMessage, mode: WakeMode) -> Result<Vec<WakeTarget>, BoardError> {
        match mode {
            WakeMode::Mention => self.route_mention(msg),
            WakeMode::Thread => self.route_thread(msg),
            WakeMode::Channel => self.route_channel(msg),
        }
    }

    fn route_mention(&self, msg: &BoardMessage) -> Result<Vec<WakeTarget>, BoardError> {
        parse_mentions(&msg.message)
            .into_iter()
            .map(|name| {
                Ok(WakeTarget {
                    worker_id: self.resolve_worker(&name),
                    member: name,
                    mode: WakeMode::Mention,
                })
            })
            .collect()
    }

    fn route_thread(&self, msg: &BoardMessage) -> Result<Vec<WakeTarget>, BoardError> {
        let Some(thread_id) = &msg.thread_id else {
            return Ok(vec![]); // not a thread reply — nothing to wake
        };
        let thread = self.store.thread_messages(&msg.swarm_id, thread_id)?;
        // Parent = most recent other message in the thread (oldest-first list).
        let parent = thread.iter().rev().find(|m| m.id != msg.id);
        Ok(parent
            .map(|p| {
                vec![WakeTarget {
                    worker_id: self.resolve_worker(&p.sender_id),
                    member: p.sender_id.clone(),
                    mode: WakeMode::Thread,
                }]
            })
            .unwrap_or_default())
    }

    fn route_channel(&self, msg: &BoardMessage) -> Result<Vec<WakeTarget>, BoardError> {
        let senders = self.store.distinct_senders(&msg.swarm_id)?;
        Ok(senders
            .into_iter()
            .filter(|s| s != &msg.sender_id)
            .map(|member| WakeTarget {
                worker_id: self.resolve_worker(&member),
                member,
                mode: WakeMode::Channel,
            })
            .collect())
    }

    /// Resolve a board identifier to a registered fleet worker id.
    ///
    /// Tries worker id first, then worker name — board senders are stored as
    /// opaque strings and may be either.
    fn resolve_worker(&self, id_or_name: &str) -> Option<String> {
        if let Ok(Some(w)) = self.store.get_worker(id_or_name) {
            return Some(w.id);
        }
        self.store
            .get_worker_by_name(id_or_name)
            .ok()
            .flatten()
            .map(|w| w.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_store::{TaskStatus, WorkerStatus};
    use tempfile::tempdir;

    fn test_store() -> (StateStore, tempfile::TempDir) {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.db");
        let store = StateStore::open(&path).unwrap();
        (store, dir)
    }

    #[test]
    fn parse_mentions_basics() {
        assert_eq!(parse_mentions("@worker-2 check this"), vec!["worker-2"]);
        assert_eq!(
            parse_mentions("hey @alice and @bob, also @alice again"),
            vec!["alice", "bob"]
        );
        assert!(parse_mentions("no mentions here").is_empty());
        assert!(parse_mentions("@").is_empty());
        // email-style tokens must not parse as mentions
        assert!(parse_mentions("ping root@host.example").is_empty());
        // mention at start-of-text and after punctuation-adjacent whitespace
        assert_eq!(
            parse_mentions("@coordinator plan posted"),
            vec!["coordinator"]
        );
    }

    #[test]
    fn mention_mode_routes_to_named_worker() {
        let (store, _dir) = test_store();
        let (worker, _token) = store
            .register_worker("worker-2".to_string(), vec![], None)
            .unwrap();
        let router = BoardRouter::new(&store);

        let routed = router
            .post_and_route(
                "swarm-001",
                BoardRole::Coordinator,
                "coordinator",
                "@worker-2 please start task alpha",
                None,
                WakeMode::Mention,
            )
            .unwrap();

        assert_eq!(routed.wakes.len(), 1);
        assert_eq!(routed.wakes[0].member, "worker-2");
        assert_eq!(
            routed.wakes[0].worker_id.as_deref(),
            Some(worker.id.as_str())
        );
    }

    #[test]
    fn mention_mode_keeps_unresolved_targets() {
        let (store, _dir) = test_store();
        let router = BoardRouter::new(&store);

        let routed = router
            .post_and_route(
                "swarm-001",
                BoardRole::Worker,
                "worker-1",
                "@ghost needs review",
                None,
                WakeMode::Mention,
            )
            .unwrap();

        assert_eq!(routed.wakes.len(), 1);
        assert_eq!(routed.wakes[0].member, "ghost");
        assert_eq!(routed.wakes[0].worker_id, None); // not a registered worker — still a wake target
    }

    #[test]
    fn thread_mode_wakes_parent_sender() {
        let (store, _dir) = test_store();
        let router = BoardRouter::new(&store);

        // Coordinator opens a thread; worker replies in it.
        router
            .post_and_route(
                "swarm-001",
                BoardRole::Coordinator,
                "coordinator",
                "plan v1 posted",
                Some("thread-a"),
                WakeMode::Mention,
            )
            .unwrap();
        let reply = router
            .post_and_route(
                "swarm-001",
                BoardRole::Worker,
                "worker-1",
                "@coordinator question about step 2",
                Some("thread-a"),
                WakeMode::Thread,
            )
            .unwrap();

        assert_eq!(reply.wakes.len(), 1);
        assert_eq!(reply.wakes[0].member, "coordinator");
        assert_eq!(reply.wakes[0].mode, WakeMode::Thread);
    }

    #[test]
    fn thread_mode_without_thread_is_empty() {
        let (store, _dir) = test_store();
        let router = BoardRouter::new(&store);

        let routed = router
            .post_and_route(
                "swarm-001",
                BoardRole::Worker,
                "worker-1",
                "loose comment",
                None,
                WakeMode::Thread,
            )
            .unwrap();
        assert!(routed.wakes.is_empty());
    }

    #[test]
    fn channel_mode_broadcasts_except_poster() {
        let (store, _dir) = test_store();
        let router = BoardRouter::new(&store);

        for sender in ["coordinator", "worker-1", "worker-2"] {
            store
                .post_message("swarm-001", BoardRole::Worker, sender, "hello", None)
                .unwrap();
        }

        let routed = router
            .post_and_route(
                "swarm-001",
                BoardRole::Verifier,
                "verifier-1",
                "status check",
                None,
                WakeMode::Channel,
            )
            .unwrap();

        // verifier-1 is new to the board → all 3 prior senders wake; poster excluded.
        let members: Vec<&str> = routed.wakes.iter().map(|w| w.member.as_str()).collect();
        assert_eq!(members, vec!["coordinator", "worker-1", "worker-2"]);
        assert!(routed.wakes.iter().all(|w| w.mode == WakeMode::Channel));
    }

    #[test]
    fn channel_mode_excludes_poster() {
        let (store, _dir) = test_store();
        let router = BoardRouter::new(&store);

        store
            .post_message(
                "swarm-001",
                BoardRole::Coordinator,
                "coordinator",
                "a",
                None,
            )
            .unwrap();
        store
            .post_message("swarm-001", BoardRole::Worker, "worker-1", "b", None)
            .unwrap();

        let routed = router
            .post_and_route(
                "swarm-001",
                BoardRole::Coordinator,
                "coordinator",
                "broadcast",
                None,
                WakeMode::Channel,
            )
            .unwrap();

        assert_eq!(routed.wakes.len(), 1);
        assert_eq!(routed.wakes[0].member, "worker-1");
    }

    /// Spec §5 Phase B.3: coordinator assigns → worker wakes → posts to board,
    /// threaded through the task lifecycle and verifier sign-off.
    #[test]
    fn integration_coordinator_assigns_worker_wakes_posts() {
        let (store, _dir) = test_store();
        let router = BoardRouter::new(&store);

        // 1. Coordinator decomposes: goal + task (swarm scope ≡ goal id).
        let goal = store
            .create_goal("Swarm integration run".to_string())
            .unwrap();
        let task = store
            .create_task(&goal.id, "build artifact".to_string())
            .unwrap();
        assert_eq!(task.status, TaskStatus::Pending);

        // 2. Coordinator assigns the task to a registered worker.
        let (worker, _token) = store
            .register_worker("worker-1".to_string(), vec![], None)
            .unwrap();
        store.assign_task(&task.id, &worker.id).unwrap();
        assert_eq!(
            store.get_task(&task.id).unwrap().unwrap().status,
            TaskStatus::Assigned
        );

        // 3. Coordinator posts the plan (opening a thread) with an @mention →
        //    wake routes to worker-1.
        let plan = router
            .post_and_route(
                &goal.id,
                BoardRole::Coordinator,
                "coordinator",
                &format!("@worker-1 task {} is yours", task.id),
                Some("plan-thread"),
                WakeMode::Mention,
            )
            .unwrap();
        assert_eq!(plan.wakes.len(), 1);
        assert_eq!(plan.wakes[0].worker_id.as_deref(), Some(worker.id.as_str()));

        // 4. Worker acknowledges in the plan's thread; thread wake returns to
        //    the coordinator (parent sender).
        let ack = router
            .post_and_route(
                &goal.id,
                BoardRole::Worker,
                "worker-1",
                "@coordinator starting now",
                Some("plan-thread"),
                WakeMode::Thread,
            )
            .unwrap();
        assert_eq!(ack.wakes.len(), 1);
        assert_eq!(ack.wakes[0].member, "coordinator");

        // 5. Worker completes the task; verifier reviews and signs off.
        store
            .complete_task(&task.id, Some("artifact built".to_string()))
            .unwrap();
        let signoff = router
            .post_and_route(
                &goal.id,
                BoardRole::Verifier,
                "verifier-1",
                "approved — work verified",
                None,
                WakeMode::Mention,
            )
            .unwrap();
        assert!(signoff.message.role.can_sign_off());
        store.mark_signed_off(&signoff.message.id).unwrap();

        // 6. swarm_wait finds the sign-off; board persisted all messages.
        let waited = store.swarm_wait(&goal.id).unwrap().expect("sign-off");
        assert_eq!(waited.role, BoardRole::Verifier);
        assert_eq!(store.read_board(&goal.id, 10).unwrap().len(), 3);

        // Worker heartbeat keeps the member fresh for stall detection (Phase C hook).
        store.heartbeat(&worker.id).unwrap();
        assert_eq!(
            store.get_worker(&worker.id).unwrap().unwrap().status,
            WorkerStatus::Online
        );
    }
}
