//! Tests for board read cursors + unread tracking (SWARM-BOARD-SPEC Phase D.1).

use super::{BoardRouter, parse_mentions};
use crate::state_store::{BoardRole, StateStore};
use tempfile::tempdir;

fn test_store() -> (StateStore, tempfile::TempDir) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("test.db");
    let store = StateStore::open(&path).unwrap();
    (store, dir)
}

#[test]
fn unread_returns_only_mention_addressed_posts() {
    let (store, _dir) = test_store();
    let router = BoardRouter::new(&store);

    store
        .post_message(
            "s1",
            BoardRole::Coordinator,
            "coord",
            "@worker-1 your task",
            None,
        )
        .unwrap();
    store
        .post_message(
            "s1",
            BoardRole::Worker,
            "worker-2",
            "broadcast progress",
            None,
        )
        .unwrap();
    store
        .post_message(
            "s1",
            BoardRole::Coordinator,
            "coord",
            "@worker-2 your task too",
            None,
        )
        .unwrap();

    let unread = router.unread_for("s1", "worker-1").unwrap();
    assert_eq!(unread.len(), 1);
    assert_eq!(unread[0].message, "@worker-1 your task");

    // Mentions inside code do not count as addressed (Phase D.2 parity).
    store
        .post_message(
            "s1",
            BoardRole::Worker,
            "worker-3",
            "```\n@worker-1\n```",
            None,
        )
        .unwrap();
    assert_eq!(router.unread_for("s1", "worker-1").unwrap().len(), 1);
}

#[test]
fn mark_read_clears_unread_and_new_posts_accumulate() {
    let (store, _dir) = test_store();
    let router = BoardRouter::new(&store);

    store
        .post_message(
            "s1",
            BoardRole::Coordinator,
            "coord",
            "@worker-1 first",
            None,
        )
        .unwrap();
    assert_eq!(router.unread_for("s1", "worker-1").unwrap().len(), 1);

    let cursor = router.mark_read("s1", "worker-1").unwrap();
    assert!(cursor > 0);
    assert!(router.unread_for("s1", "worker-1").unwrap().is_empty());

    store
        .post_message(
            "s1",
            BoardRole::Coordinator,
            "coord",
            "@worker-1 second",
            None,
        )
        .unwrap();
    let unread = router.unread_for("s1", "worker-1").unwrap();
    assert_eq!(unread.len(), 1);
    assert_eq!(unread[0].message, "@worker-1 second");
}

#[test]
fn cursors_are_per_member_and_per_swarm() {
    let (store, _dir) = test_store();
    let router = BoardRouter::new(&store);

    store
        .post_message(
            "s1",
            BoardRole::Coordinator,
            "coord",
            "@worker-1 @worker-2 task",
            None,
        )
        .unwrap();
    router.mark_read("s1", "worker-1").unwrap();

    // worker-2 never acked — the shared post is still unread for them.
    assert_eq!(router.unread_for("s1", "worker-2").unwrap().len(), 1);
    assert!(router.unread_for("s1", "worker-1").unwrap().is_empty());

    // Same member, different swarm: independent cursor.
    store
        .post_message(
            "s2",
            BoardRole::Coordinator,
            "coord",
            "@worker-1 other run",
            None,
        )
        .unwrap();
    assert_eq!(router.unread_for("s2", "worker-1").unwrap().len(), 1);
}

#[test]
fn unread_survives_store_reopen() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("test.db");
    {
        let store = StateStore::open(&path).unwrap();
        store
            .post_message(
                "s1",
                BoardRole::Coordinator,
                "coord",
                "@worker-1 ping",
                None,
            )
            .unwrap();
    }
    // Fresh connection: the mention is still unread (no cursor was ever set).
    let store = StateStore::open(&path).unwrap();
    let router = BoardRouter::new(&store);
    assert_eq!(router.unread_for("s1", "worker-1").unwrap().len(), 1);

    // Ack, then reopen again: now empty. (NLL ends the router's borrow at its
    // last use; dropping the store closes the first connection.)
    router.mark_read("s1", "worker-1").unwrap();
    drop(store);
    let store = StateStore::open(&path).unwrap();
    let router = BoardRouter::new(&store);
    assert!(router.unread_for("s1", "worker-1").unwrap().is_empty());

    // Sanity: the parser used for addressing is the code-aware one.
    assert_eq!(parse_mentions("@worker-1 ping"), vec!["worker-1"]);
}
