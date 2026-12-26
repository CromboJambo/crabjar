//! Tests for explicit recipients (Phase D.3) and whole-thread wake (Phase D.4).

use std::time::Duration;

use super::{BoardRouter, WakeMode};
use crate::state_store::{BoardRole, StateStore};
use tempfile::tempdir;

fn test_store() -> (StateStore, tempfile::TempDir) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("test.db");
    let store = StateStore::open(&path).unwrap();
    (store, dir)
}

fn names(targets: &[super::WakeTarget]) -> Vec<&str> {
    targets.iter().map(|w| w.member.as_str()).collect()
}

#[test]
fn explicit_recipient_wakes_without_mention() {
    let (store, _dir) = test_store();
    let router = BoardRouter::new(&store);

    // No @mention in text — the recipient list alone addresses worker-2.
    let routed = router
        .post_and_route_to(
            "s1",
            BoardRole::Coordinator,
            "coord",
            "your output is needed for step 3",
            &["worker-2".to_string()],
            None,
            WakeMode::Mention,
        )
        .unwrap();

    assert_eq!(names(&routed.wakes), vec!["worker-2"]);
    // Recipients round-trip through the store.
    assert_eq!(routed.message.recipients, vec!["worker-2".to_string()]);
}

#[test]
fn recipient_and_mention_union_deduplicated() {
    let (store, _dir) = test_store();
    let router = BoardRouter::new(&store);

    let routed = router
        .post_and_route_to(
            "s1",
            BoardRole::Coordinator,
            "coord",
            "@worker-2 and @worker-3 review this",
            &["worker-3".to_string(), "worker-4".to_string()],
            None,
            WakeMode::Mention,
        )
        .unwrap();

    // Mentions first, then recipient-only additions; no duplicates.
    assert_eq!(
        names(&routed.wakes),
        vec!["worker-2", "worker-3", "worker-4"]
    );
}

#[test]
fn recipients_join_channel_mode_wakes() {
    let (store, _dir) = test_store();
    let router = BoardRouter::new(&store);

    // Another member posts first so the channel has a participant.
    store
        .post_message("s1", BoardRole::Worker, "worker-1", "hello", None)
        .unwrap();

    let routed = router
        .post_and_route_to(
            "s1",
            BoardRole::Coordinator,
            "coord",
            "status update",
            &["worker-9".to_string()],
            None,
            WakeMode::Channel,
        )
        .unwrap();

    // pi-swarm `to[]` is orthogonal to wake rules: the recipient wakes even
    // though the mode is channel broadcast.
    assert!(routed.wakes.iter().any(|w| w.member == "worker-9"));
}

#[test]
fn unread_counts_recipients_as_addressed() {
    let (store, _dir) = test_store();
    let router = BoardRouter::new(&store);

    store
        .post_message_with_recipients(
            "s1",
            BoardRole::Coordinator,
            "coord",
            "private note",
            &["worker-1".to_string()],
            None,
        )
        .unwrap();

    assert_eq!(router.unread_for("s1", "worker-1").unwrap().len(), 1);
    // Not addressed to worker-2 — broadcast-style exclusion still holds.
    assert!(router.unread_for("s1", "worker-2").unwrap().is_empty());
}

#[test]
fn whole_thread_wakes_all_participants() {
    let (store, _dir) = test_store();
    let router = BoardRouter::new(&store);

    // Three participants in one thread; the newest post wakes all others.
    for sender in ["alice", "bob", "carol"] {
        store
            .post_message("s1", BoardRole::Worker, sender, "update", Some("t1"))
            .unwrap();
    }
    let last = store.all_messages("s1").unwrap().pop().unwrap();

    let wakes = router.route(&last, WakeMode::Thread).unwrap();
    let mut woke: Vec<&str> = names(&wakes);
    woke.sort_unstable();
    assert_eq!(woke, vec!["alice", "bob"]);
}

#[test]
fn thread_wait_wakes_older_participant() {
    let (store, _dir) = test_store();
    // Thread opened by alice; bob replies; then a new post arrives. The waiter
    // is alice — an older participant, not the most recent sender (Phase D.4:
    // whole-thread wake changed eligibility from "latest sender" to
    // "any participant").
    store
        .post_message("s1", BoardRole::Coordinator, "alice", "plan v1", Some("t1"))
        .unwrap();
    store
        .post_message("s1", BoardRole::Worker, "bob", "question", Some("t1"))
        .unwrap();

    let router = BoardRouter::new(&store);
    // Post the wake trigger after the waiter starts listening.
    let store2 = {
        let path = _dir.path().join("test.db");
        StateStore::open(&path).unwrap()
    };
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        let _ = store2.post_message("s1", BoardRole::Worker, "carol", "follow-up", Some("t1"));
    });

    let woke = router
        .wait_for_wake(
            "s1",
            "alice",
            Duration::from_secs(5),
            Duration::from_millis(50),
        )
        .unwrap()
        .expect("older thread participant should wake");
    assert_eq!(woke.wakes[0].mode, WakeMode::Thread);
}
