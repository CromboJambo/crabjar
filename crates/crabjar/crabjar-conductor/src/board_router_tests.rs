//! Tests for [`crate::board_router`] (split out per 500 LoC module gate).

use std::time::Duration;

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
        .post_and_route_with_limits(
            "swarm-001",
            BoardRole::Coordinator,
            "coordinator",
            "broadcast",
            None,
            WakeMode::Channel,
            &PacingLimits::unlimited(), // routing test — pacing checked separately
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

// ─── Pacing (spec §2.2, pi-swarm limits) ──────────────────────

/// One-line post helper for pacing tests.
fn paced_post(
    router: &BoardRouter<'_>,
    swarm: &str,
    sender: &str,
    text: &str,
    limits: &PacingLimits,
) -> Result<RoutedPost, BoardError> {
    router.post_and_route_with_limits(
        swarm,
        BoardRole::Worker,
        sender,
        text,
        None,
        WakeMode::Mention,
        limits,
    )
}

#[test]
fn pacing_rejects_rapid_repeat_post() {
    let (store, _dir) = test_store();
    let router = BoardRouter::new(&store);
    let limits = PacingLimits {
        min_post_gap_secs: 5,
        max_posts_per_sender: 40,
    };

    paced_post(&router, "swarm-001", "worker-1", "first", &limits).unwrap();
    let err = paced_post(&router, "swarm-001", "worker-1", "second", &limits).unwrap_err();
    assert!(
        matches!(err, BoardError::PostTooSoon { retry_after_secs } if (1..=5).contains(&retry_after_secs)),
        "got {err:?}"
    );

    // A different sender is unaffected.
    paced_post(&router, "swarm-001", "worker-2", "first", &limits).unwrap();
}

#[test]
fn pacing_allows_post_after_gap() {
    let (store, _dir) = test_store();
    let router = BoardRouter::new(&store);
    let limits = PacingLimits {
        min_post_gap_secs: 1,
        max_posts_per_sender: 40,
    };

    paced_post(&router, "swarm-001", "worker-1", "first", &limits).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    paced_post(&router, "swarm-001", "worker-1", "second", &limits).unwrap();
}

#[test]
fn pacing_enforces_sender_budget() {
    let (store, _dir) = test_store();
    let router = BoardRouter::new(&store);
    let limits = PacingLimits {
        min_post_gap_secs: 0,
        max_posts_per_sender: 2,
    };

    for i in 0..2 {
        paced_post(
            &router,
            "swarm-001",
            "worker-1",
            &format!("post {i}"),
            &limits,
        )
        .unwrap();
    }
    let err = paced_post(&router, "swarm-001", "worker-1", "post 2", &limits).unwrap_err();
    assert!(matches!(err, BoardError::MaxPostsExceeded { limit: 2 }));
}

#[test]
fn pacing_is_per_swarm() {
    let (store, _dir) = test_store();
    let router = BoardRouter::new(&store);
    let limits = PacingLimits {
        min_post_gap_secs: 0,
        max_posts_per_sender: 1,
    };

    paced_post(&router, "swarm-a", "worker-1", "a1", &limits).unwrap();
    assert!(paced_post(&router, "swarm-a", "worker-1", "a2", &limits).is_err());
    // Budget is per-swarm: a fresh board accepts the first post.
    paced_post(&router, "swarm-b", "worker-1", "b1", &limits).unwrap();
}

// ─── Blocking wake wait (spec §4.1) ───────────────────────────

/// Second store on the same db file = a separate "process" posting to the
/// board while the waiter blocks (StateStore is not Sync).
fn second_store(dir: &tempfile::TempDir) -> StateStore {
    StateStore::open(dir.path().join("test.db")).unwrap()
}

/// Wait helper with the test-typical poll interval.
fn wait(
    router: &BoardRouter<'_>,
    swarm: &str,
    member: &str,
    timeout: Duration,
) -> Result<Option<RoutedPost>, BoardError> {
    router.wait_for_wake(swarm, member, timeout, Duration::from_millis(50))
}

/// Spawn a "second process" (separate store on the same db file) that posts
/// from the coordinator after a short delay — activity for a waiter to catch.
fn spawn_poster(store: StateStore, text: &'static str, thread: Option<&'static str>) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        store
            .post_message(
                "swarm-001",
                BoardRole::Coordinator,
                "coordinator",
                text,
                thread,
            )
            .unwrap();
    });
}

#[test]
fn wait_for_wake_returns_mention_target() {
    let (store, dir) = test_store();
    let store2 = second_store(&dir);
    spawn_poster(store2, "@worker-1 go", None);

    let router = BoardRouter::new(&store);
    let woke = wait(&router, "swarm-001", "worker-1", Duration::from_secs(5))
        .unwrap()
        .expect("mention wake");
    assert_eq!(woke.wakes.len(), 1);
    assert_eq!(woke.wakes[0].member, "worker-1");
    assert_eq!(woke.wakes[0].mode, WakeMode::Mention);
}

#[test]
fn wait_for_wake_times_out_without_new_activity() {
    let (store, _dir) = test_store();
    // Pre-existing post: not a *new* wake for anyone.
    store
        .post_message("swarm-001", BoardRole::Worker, "worker-2", "earlier", None)
        .unwrap();

    let router = BoardRouter::new(&store);
    let woke = wait(&router, "swarm-001", "worker-1", Duration::from_millis(200)).unwrap();
    assert!(woke.is_none());
}

#[test]
fn wait_for_wake_ignores_posts_addressed_to_others() {
    let (store, dir) = test_store();
    let store2 = second_store(&dir);
    spawn_poster(store2, "@worker-2 go", None);

    let router = BoardRouter::new(&store);
    // worker-1 waits: the @worker-2 post must not wake them.
    let woke = wait(&router, "swarm-001", "worker-1", Duration::from_millis(400)).unwrap();
    assert!(woke.is_none());
}

#[test]
fn wait_for_wake_broadcast_wakes_member() {
    let (store, dir) = test_store();
    let store2 = second_store(&dir);
    spawn_poster(store2, "status update: all green", None);

    let router = BoardRouter::new(&store);
    let woke = wait(&router, "swarm-001", "worker-1", Duration::from_secs(5))
        .unwrap()
        .expect("broadcast wake");
    assert_eq!(woke.wakes[0].mode, WakeMode::Channel);
}

#[test]
fn wait_for_wake_thread_reply_wakes_parent_sender() {
    let (store, dir) = test_store();
    // Coordinator opens a thread first (seen at wait start).
    store
        .post_message(
            "swarm-001",
            BoardRole::Coordinator,
            "coordinator",
            "plan v1",
            Some("thread-a"),
        )
        .unwrap();
    let store2 = second_store(&dir);
    spawn_poster(store2, "question about step 2", Some("thread-a"));

    let router = BoardRouter::new(&store);
    let woke = wait(&router, "swarm-001", "coordinator", Duration::from_secs(5))
        .unwrap()
        .expect("thread wake");
    assert_eq!(woke.wakes[0].member, "coordinator");
    assert_eq!(woke.wakes[0].mode, WakeMode::Thread);
}
