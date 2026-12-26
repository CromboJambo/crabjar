//! Tests for code-block-aware mention parsing (SWARM-BOARD-SPEC Phase D.2).
//!
//! pi-swarm parity: a `@name` inside fenced or inline code never wakes anyone
//! (`src/board/mentions.ts` strips code before parsing).

use super::{WakeMode, parse_mentions};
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
fn mentions_inside_fenced_block_do_not_parse() {
    let text = "look at this:\n```rust\n@worker-2 run the tests\n```\n@worker-2 please confirm";
    assert_eq!(parse_mentions(text), vec!["worker-2"]);
}

#[test]
fn mentions_inside_inline_code_do_not_parse() {
    // The pi-swarm motivating case: a decorator/annotation in a snippet.
    assert!(parse_mentions("the `@pytest.fixture` marker").is_empty());
    assert_eq!(
        parse_mentions("use `@worker-2` but mean @worker-2"),
        vec!["worker-2"]
    );
}

#[test]
fn unclosed_fence_consumes_rest_of_text() {
    let text = "before @alice\n```\n@bob and @carol never wake";
    assert_eq!(parse_mentions(text), vec!["alice"]);
}

#[test]
fn multiple_fenced_blocks_stripped_independently() {
    let text = "@alice\n```\n@bob\n```\nmiddle @carol\n```\n@dave\n```\nend";
    assert_eq!(parse_mentions(text), vec!["alice", "carol"]);
}

#[test]
fn unmatched_backtick_kept_as_literal() {
    // A lone backtick has no pair; the text after it still parses.
    assert_eq!(parse_mentions("odd ` tick @bob here"), vec!["bob"]);
}

#[test]
fn fenced_mention_does_not_wake_via_routing() {
    let (store, _dir) = test_store();
    store
        .register_worker("worker-2".to_string(), vec![], None)
        .unwrap();
    let router = BoardRouter::new(&store);

    // Pacing is per-sender with a 5s default gap — unlimited for this test.
    let routed = router
        .post_and_route_with_limits(
            "swarm-001",
            BoardRole::Coordinator,
            "coordinator",
            "config:\n```yaml\nnotify: @worker-2\n```\nreal ask @worker-2 now",
            None,
            WakeMode::Mention,
            &super::PacingLimits::unlimited(),
        )
        .unwrap();

    // One wake (the prose mention), not two — and the fenced one resolved to
    // nothing extra. Duplicates collapse anyway, so assert via message count
    // of distinct members: exactly worker-2, once.
    assert_eq!(routed.wakes.len(), 1);
    assert_eq!(routed.wakes[0].member, "worker-2");

    // Same post shape without the fence would also yield one wake — the point
    // is a snippet-only mention yields zero:
    let routed2 = router
        .post_and_route_with_limits(
            "swarm-001",
            BoardRole::Coordinator,
            "coordinator-2",
            "```\n@worker-2\n```",
            None,
            WakeMode::Mention,
            &super::PacingLimits::unlimited(),
        )
        .unwrap();
    assert!(routed2.wakes.is_empty());
}
