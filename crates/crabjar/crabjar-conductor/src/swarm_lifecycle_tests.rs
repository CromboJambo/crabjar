//! Tests for [`crate::swarm_lifecycle`] (split out per 500 LoC module gate).

use super::*;
use crate::task_spec::WorkerResources;
use tempfile::tempdir;

fn test_store() -> (StateStore, tempfile::TempDir) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("test.db");
    let store = StateStore::open(&path).unwrap();
    (store, dir)
}

/// Register a worker assigned to a task under the swarm's goal.
fn setup_member(store: &StateStore, goal_id: &str, name: &str) -> String {
    let task = store.create_task(goal_id, format!("{name} work")).unwrap();
    let (worker, _token) = store
        .register_worker(name.to_string(), vec![], None)
        .unwrap();
    store.assign_task(&task.id, &worker.id).unwrap();
    worker.id
}

#[test]
fn stall_flags_stale_worker_and_marks_latest_message() {
    let (store, _dir) = test_store();
    let goal = store.create_goal("stall run".to_string()).unwrap();
    let fresh_id = setup_member(&store, &goal.id, "worker-fresh");
    let stale_id = setup_member(&store, &goal.id, "worker-stale");

    // Fresh worker heartbeats now; stale worker's last heartbeat is old.
    store.heartbeat(&fresh_id).unwrap();
    let old = Utc::now() - chrono::Duration::seconds(600);
    store.update_worker_last_heartbeat(&stale_id, &old).unwrap();

    // Both post to the board; stale worker posts last.
    store
        .post_message(&goal.id, BoardRole::Worker, "worker-fresh", "working", None)
        .unwrap();
    let stale_msg = store
        .post_message(
            &goal.id,
            BoardRole::Worker,
            "worker-stale",
            "halfway done",
            None,
        )
        .unwrap();

    let monitor = SwarmMonitor::new(&store);
    let report = monitor.check_stalls(&goal.id, 300).unwrap();

    assert_eq!(report.checked, 2);
    assert_eq!(report.stalled.len(), 1);
    assert_eq!(report.stalled[0].worker_id, stale_id);
    assert_eq!(report.stalled[0].reason, StallReason::HeartbeatStale);
    assert!(report.stalled[0].age_secs.unwrap() >= 600);

    // Board reflects the flag; fresh worker's message untouched.
    let msgs = store.all_messages(&goal.id).unwrap();
    let flagged = msgs.iter().find(|m| m.id == stale_msg.id).unwrap();
    assert_eq!(flagged.status, BoardMessageStatus::Stalled);
    assert!(
        msgs.iter()
            .filter(|m| m.sender_id == "worker-fresh")
            .all(|m| m.status == BoardMessageStatus::Active)
    );
}

#[test]
fn stall_monitor_is_self_healing_after_wake() {
    let (store, _dir) = test_store();
    let goal = store.create_goal("wake run".to_string()).unwrap();
    let wid = setup_member(&store, &goal.id, "worker-1");
    store
        .post_message(&goal.id, BoardRole::Worker, "worker-1", "stuck", None)
        .unwrap();

    let monitor = SwarmMonitor::new(&store);

    // Pass 1: no heartbeat ever → flagged.
    let report = monitor.check_stalls(&goal.id, 300).unwrap();
    assert_eq!(report.stalled.len(), 1);
    assert_eq!(report.stalled[0].reason, StallReason::NoHeartbeat);

    // Wake: heartbeat resumes.
    store.heartbeat(&wid).unwrap();

    // Pass 2: fresh → flag cleared, member reported resumed.
    let report = monitor.check_stalls(&goal.id, 300).unwrap();
    assert!(report.stalled.is_empty());
    assert_eq!(report.resumed, vec!["worker-1".to_string()]);

    let msgs = store.all_messages(&goal.id).unwrap();
    assert!(msgs.iter().all(|m| m.status == BoardMessageStatus::Active));
}

#[test]
fn stall_flags_stale_resource_snapshot() {
    let (store, _dir) = test_store();
    let goal = store.create_goal("snapshot run".to_string()).unwrap();
    let wid = setup_member(&store, &goal.id, "worker-1");

    // Fresh heartbeat but an hour-old resource snapshot.
    store.heartbeat(&wid).unwrap();
    let stale_snapshot = WorkerResources {
        max_ram_mb: 16384,
        available_ram_mb: 8192,
        gpu_count: 1,
        gpus_available: 1,
        reported_at: (Utc::now() - chrono::Duration::seconds(3600)).to_rfc3339(),
    };
    store
        .update_worker_resources(&wid, &stale_snapshot)
        .unwrap();

    let monitor = SwarmMonitor::new(&store);
    let report = monitor.check_stalls(&goal.id, 300).unwrap();
    assert_eq!(report.stalled.len(), 1);
    assert_eq!(report.stalled[0].reason, StallReason::SnapshotStale);
}

#[test]
fn finish_refuses_without_signoff() {
    let (store, _dir) = test_store();
    let goal = store.create_goal("no signoff".to_string()).unwrap();
    store
        .post_message(
            &goal.id,
            BoardRole::Worker,
            "worker-1",
            "still working",
            None,
        )
        .unwrap();

    let report = swarm_finish(&store, &goal.id, None).unwrap();
    assert!(!report.signed_off);
    assert!(report.terminal_message_id.is_none());
    // No side effects: board unchanged.
    assert_eq!(store.all_messages(&goal.id).unwrap().len(), 1);
}

#[test]
fn finish_posts_terminal_message_after_signoff() {
    let (store, _dir) = test_store();
    let goal = store.create_goal("finish run".to_string()).unwrap();
    let signoff = store
        .post_message(
            &goal.id,
            BoardRole::Verifier,
            "verifier-1",
            "approved",
            None,
        )
        .unwrap();
    store.mark_signed_off(&signoff.id).unwrap();

    let report = swarm_finish(&store, &goal.id, None).unwrap();
    assert!(report.signed_off);
    assert!(report.released.is_empty()); // no riod client → release skipped
    assert!(report.terminal_message_id.is_some());

    // Terminal message is on the board and auditable.
    let msgs = store.all_messages(&goal.id).unwrap();
    let terminal = msgs.last().unwrap();
    assert_eq!(terminal.role, BoardRole::Coordinator);
    assert!(terminal.message.contains("swarm_finish"));
    assert!(terminal.message.contains("0 allocation(s) released"));
}

#[test]
fn allocations_for_swarm_filters_by_purpose() {
    use riod_client::Allocation;
    let mk = |id: &str, purpose: &str| Allocation {
        id: id.to_string(),
        client_id: "conductor".to_string(),
        purpose: purpose.to_string(),
        gpus: vec![],
        cpu_percent: 0.0,
        ram_mb: 0,
        granted_at: Utc::now(),
        expires_at: Utc::now(),
        last_heartbeat: Utc::now(),
        cgroup_path: None,
    };
    let allocs = vec![
        mk("alloc-1", "swarm:run-abc"),
        mk("alloc-2", "swarm:run-xyz"),
        mk("alloc-3", "other-purpose"),
        mk("alloc-4", "swarm:run-abc"),
    ];

    let mine = allocations_for_swarm(&allocs, "run-abc");
    let ids: Vec<&str> = mine.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, vec!["alloc-1", "alloc-4"]);
    assert!(allocations_for_swarm(&allocs, "run-none").is_empty());
}

/// Spec §5 C.3 (in-process): full swarm run — decompose → assign → board →
/// wakes → mid-run stall → wake recovery → verifier sign-off → finish.
#[test]
fn e2e_full_swarm_lifecycle() {
    let (store, _dir) = test_store();
    let router = crate::board_router::BoardRouter::new(&store);
    use crate::board_router::WakeMode;

    // 1. Coordinator decomposes: goal + two tasks, two workers.
    let goal = store.create_goal("e2e swarm run".to_string()).unwrap();
    let w1 = setup_member(&store, &goal.id, "worker-1");
    let w2 = setup_member(&store, &goal.id, "worker-2");
    store.heartbeat(&w1).unwrap();
    store.heartbeat(&w2).unwrap();

    // 2. Coordinator posts the plan; mention wakes worker-1.
    let plan = router
        .post_and_route(
            &goal.id,
            BoardRole::Coordinator,
            "coordinator",
            "@worker-1 and @worker-2 begin",
            Some("plan"),
            WakeMode::Mention,
        )
        .unwrap();
    assert_eq!(plan.wakes.len(), 2);

    // 3. worker-1 acks in-thread; thread wake returns to coordinator.
    let ack = router
        .post_and_route(
            &goal.id,
            BoardRole::Worker,
            "worker-1",
            "@coordinator on it",
            Some("plan"),
            WakeMode::Thread,
        )
        .unwrap();
    assert_eq!(ack.wakes[0].member, "coordinator");

    // worker-2 posts progress before going silent (a member with no board
    // post has nothing to flag — resumed is a board-state event).
    store
        .post_message(
            &goal.id,
            BoardRole::Worker,
            "worker-2",
            "starting work",
            None,
        )
        .unwrap();

    // 4. Mid-run: worker-2 goes silent → stall monitor flags them.
    let old = Utc::now() - chrono::Duration::seconds(600);
    store.update_worker_last_heartbeat(&w2, &old).unwrap();
    let monitor = SwarmMonitor::new(&store);
    let report = monitor.check_stalls(&goal.id, 300).unwrap();
    assert_eq!(report.stalled.len(), 1);
    assert_eq!(report.stalled[0].worker_id, w2);

    // 5. Wake: worker-2 heartbeats again → next pass resumes them.
    store.heartbeat(&w2).unwrap();
    let report = monitor.check_stalls(&goal.id, 300).unwrap();
    assert!(report.stalled.is_empty());
    assert_eq!(report.resumed, vec!["worker-2".to_string()]);

    // 6. Work completes; verifier signs off.
    for task in store.list_tasks_for_goal(&goal.id).unwrap() {
        store
            .complete_task(&task.id, Some("done".to_string()))
            .unwrap();
    }
    let signoff = router
        .post_and_route(
            &goal.id,
            BoardRole::Verifier,
            "verifier-1",
            "all tasks verified",
            None,
            WakeMode::Mention,
        )
        .unwrap();
    store.mark_signed_off(&signoff.message.id).unwrap();

    // 7. swarm_finish closes the run (no riod client → board-only close).
    let finish = swarm_finish(&store, &goal.id, None).unwrap();
    assert!(finish.signed_off);
    assert!(finish.terminal_message_id.is_some());

    // 8. Board persisted the whole run, append-only: plan + ack + worker-2
    //    progress + signoff + terminal.
    let msgs = store.all_messages(&goal.id).unwrap();
    assert_eq!(msgs.len(), 5);
    assert!(msgs.iter().all(|m| m.swarm_id == goal.id));
    assert!(msgs.last().unwrap().message.contains("swarm_finish"));

    // Tasks all completed under the swarm's goal scope.
    assert!(
        store
            .list_tasks_for_goal(&goal.id)
            .unwrap()
            .iter()
            .all(|t| t.status == crate::state_store::TaskStatus::Completed)
    );
}

#[test]
fn board_silence_with_waiters_flags_fresh_worker_and_self_heals() {
    let (store, _dir) = test_store();
    let goal = store.create_goal("silent run".to_string()).unwrap();
    let wid = setup_member(&store, &goal.id, "worker-1");
    store.heartbeat(&wid).unwrap(); // heartbeat fresh — signal 1 passes

    // worker-1 posts once; the coordinator's latest post @mentions worker-1.
    store
        .post_message(&goal.id, BoardRole::Worker, "worker-1", "starting", None)
        .unwrap();
    store
        .post_message(
            &goal.id,
            BoardRole::Coordinator,
            "coord",
            "@worker-1 blocked on your output",
            None,
        )
        .unwrap();

    let monitor = SwarmMonitor::new(&store);

    // silent_secs=0 → any post age qualifies; waiters present → BoardSilent.
    let cfg = StallConfig {
        silent_secs: 0,
        ..Default::default()
    };
    let report = monitor.check_stalls_with_config(&goal.id, &cfg).unwrap();
    assert_eq!(report.stalled.len(), 1);
    assert_eq!(report.stalled[0].worker_id, wid);
    assert_eq!(report.stalled[0].reason, StallReason::BoardSilent);
    assert_eq!(report.stalled[0].waiters, vec!["coord".to_string()]);

    // The flag lands on worker-1's latest board message.
    let msgs = store.all_messages(&goal.id).unwrap();
    let w1_latest = msgs
        .iter()
        .rev()
        .find(|m| m.sender_id == "worker-1")
        .unwrap();
    assert_eq!(w1_latest.status, BoardMessageStatus::Stalled);

    // Self-healing: silent_secs=MAX turns signal 2 off → flag cleared, resumed.
    let cfg2 = StallConfig {
        silent_secs: u64::MAX,
        ..Default::default()
    };
    let report2 = monitor.check_stalls_with_config(&goal.id, &cfg2).unwrap();
    assert!(report2.stalled.is_empty());
    assert_eq!(report2.resumed, vec!["worker-1".to_string()]);
}

#[test]
fn rewake_reports_stale_unread_mentions_until_acked() {
    let (store, _dir) = test_store();
    let goal = store.create_goal("rewake run".to_string()).unwrap();
    setup_member(&store, &goal.id, "worker-1");

    store
        .post_message(
            &goal.id,
            BoardRole::Coordinator,
            "coord",
            "@worker-1 please start",
            None,
        )
        .unwrap();

    let monitor = SwarmMonitor::new(&store);
    // unread_stale_secs=0 → the mention is stale immediately.
    let cfg = StallConfig {
        unread_stale_secs: 0,
        ..Default::default()
    };
    let report = monitor.check_stalls_with_config(&goal.id, &cfg).unwrap();
    assert_eq!(report.rewake.len(), 1);
    assert_eq!(report.rewake[0].member, "worker-1");
    assert_eq!(report.rewake[0].stale_unread, 1);

    // Ack clears it: the cursor advances past the mention.
    let router = BoardRouter::new(&store);
    router.mark_read(&goal.id, "worker-1").unwrap();
    let report2 = monitor.check_stalls_with_config(&goal.id, &cfg).unwrap();
    assert!(report2.rewake.is_empty());
}
