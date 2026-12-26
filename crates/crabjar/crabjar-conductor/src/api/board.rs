//! Swarm board routes (SWARM-BOARD-SPEC §4): post, read, wake-wait, stall
//! check, and finish. All handlers follow the crate convention: blocking store
//! work runs in `spawn_blocking` under `blocking_lock`.

use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::Deserialize;
use serde_json::json;

use crate::api::ConductorState;
use crate::board_router::WakeMode;
use crate::state_store::BoardRole;
use crate::swarm_lifecycle::{SwarmMonitor, swarm_finish};

/// Default stall threshold when the caller doesn't specify one.
const DEFAULT_MAX_AGE_SECS: u64 = 300;
/// Server-side cap on long-poll waits (workers re-poll after this).
const MAX_WAIT_SECS: u64 = 60;

// ─── Request bodies ────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct PostBody {
    pub swarm_id: String,
    /// "coordinator" | "worker" | "verifier" (case-insensitive).
    pub role: String,
    pub sender_id: String,
    pub message: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Explicit recipients (pi-swarm `to[]`, Phase D.3) — addressed without
    /// @mentioning in text; they join the wake mode's target set.
    #[serde(default)]
    pub recipients: Option<Vec<String>>,
    /// "mention" (default) | "thread" | "channel".
    #[serde(default)]
    pub wake_mode: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReadBoardQuery {
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct WaitQuery {
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub poll_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
pub struct StallBody {
    #[serde(default)]
    pub max_age_secs: Option<u64>,
    /// Board-silence window while others wait (pi-swarm `silentMs`, default 300).
    #[serde(default)]
    pub silent_secs: Option<u64>,
    /// Unread-mention staleness window for rewake candidates (pi-swarm
    /// `unreadMs`, default 60).
    #[serde(default)]
    pub unread_stale_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct SignoffBody {
    /// The board message (posted by a verifier) to mark as the run's sign-off.
    pub message_id: String,
}

// ─── Helpers ───────────────────────────────────────────────────────

fn parse_role(s: &str) -> Result<BoardRole, String> {
    match s.to_ascii_lowercase().as_str() {
        "coordinator" => Ok(BoardRole::Coordinator),
        "worker" => Ok(BoardRole::Worker),
        "verifier" => Ok(BoardRole::Verifier),
        other => Err(format!(
            "unknown role '{other}' (expected coordinator|worker|verifier)"
        )),
    }
}

fn parse_wake_mode(s: Option<&str>) -> Result<WakeMode, String> {
    match s.map(str::to_ascii_lowercase).as_deref() {
        None | Some("mention") => Ok(WakeMode::Mention),
        Some("thread") => Ok(WakeMode::Thread),
        Some("channel") => Ok(WakeMode::Channel),
        Some(other) => Err(format!(
            "unknown wake_mode '{other}' (expected mention|thread|channel)"
        )),
    }
}

// `json!` borrows its inputs, so the String parameter reads as unconsumed;
// the conversion at each call site is the real work.
#[allow(clippy::needless_pass_by_value)]
fn error_json(message: String) -> Json<serde_json::Value> {
    Json(json!({ "status": "error", "message": message }))
}

// ─── Handlers ──────────────────────────────────────────────────────

/// `POST /swarm/board` — append a message and get its resolved wake targets.
///
/// Pacing (pi-swarm `minPostGapS`/`maxPosts`) is enforced with default limits;
/// rejected posts return an error naming the violated limit.
pub async fn post_message_handler(
    State(conductor): State<ConductorState>,
    body: Json<PostBody>,
) -> Json<serde_json::Value> {
    let PostBody {
        swarm_id,
        role,
        sender_id,
        message,
        thread_id,
        recipients,
        wake_mode,
    } = body.0;

    let (role, mode) = match parse_role(&role)
        .and_then(|r| parse_wake_mode(wake_mode.as_deref()).map(|m| (r, m)))
    {
        Ok(pair) => pair,
        Err(e) => return error_json(e),
    };

    let result = tokio::task::spawn_blocking(move || {
        let c = conductor.blocking_lock();
        let router = crate::board_router::BoardRouter::new(c.store());
        let recipients = recipients.unwrap_or_default();
        router.post_and_route_to(
            &swarm_id,
            role,
            &sender_id,
            &message,
            &recipients,
            thread_id.as_deref(),
            mode,
        )
    })
    .await;

    match result {
        Ok(Ok(routed)) => Json(json!({
            "status": "ok",
            "message": routed.message,
            "wakes": routed.wakes.iter().map(|w| json!({
                "member": w.member,
                "worker_id": w.worker_id,
                "mode": format!("{:?}", w.mode).to_lowercase(),
            })).collect::<Vec<_>>(),
        })),
        Ok(Err(e)) => error_json(e.to_string()),
        Err(e) => error_json(format!("board post join error: {e}")),
    }
}

/// `GET /swarm/board/{swarm_id}?limit=N` — recent messages, most recent first.
pub async fn read_board_handler(
    State(conductor): State<ConductorState>,
    Path(swarm_id): Path<String>,
    Query(query): Query<ReadBoardQuery>,
) -> Json<serde_json::Value> {
    let limit = query.limit.unwrap_or(50).min(500);
    let swarm_for_task = swarm_id.clone();

    let result = tokio::task::spawn_blocking(move || {
        let c = conductor.blocking_lock();
        c.store().read_board(&swarm_for_task, limit)
    })
    .await;

    match result {
        Ok(Ok(messages)) => Json(json!({
            "status": "ok",
            "swarm_id": swarm_id,
            "messages": messages,
            "count": messages.len(),
        })),
        Ok(Err(e)) => error_json(e.to_string()),
        Err(e) => error_json(format!("board read join error: {e}")),
    }
}

/// `GET /swarm/wait/{swarm_id}/{member}?timeout_secs=N&poll_ms=M` — long-poll.
///
/// Blocks (server-side, capped at 60s) until a new post wakes `member` or the
/// timeout elapses. Wake eligibility is inferred from content: @mention, thread
/// reply to the member's post, or broadcast.
pub async fn wait_for_wake_handler(
    State(conductor): State<ConductorState>,
    Path((swarm_id, member)): Path<(String, String)>,
    Query(query): Query<WaitQuery>,
) -> Json<serde_json::Value> {
    let timeout_secs = query.timeout_secs.unwrap_or(30).clamp(1, MAX_WAIT_SECS);
    let poll_ms = query.poll_ms.unwrap_or(250).clamp(50, 2000);
    let (swarm_for_task, member_for_task) = (swarm_id.clone(), member.clone());

    let result = tokio::task::spawn_blocking(move || {
        let c = conductor.blocking_lock();
        let router = crate::board_router::BoardRouter::new(c.store());
        router.wait_for_wake(
            &swarm_for_task,
            &member_for_task,
            std::time::Duration::from_secs(timeout_secs),
            std::time::Duration::from_millis(poll_ms),
        )
    })
    .await;

    match result {
        Ok(Ok(Some(routed))) => Json(json!({
            "status": "ok",
            "woke": true,
            "message": routed.message,
            "wakes": routed.wakes.iter().map(|w| json!({
                "member": w.member,
                "worker_id": w.worker_id,
                "mode": format!("{:?}", w.mode).to_lowercase(),
            })).collect::<Vec<_>>(),
        })),
        Ok(Ok(None)) => Json(json!({
            "status": "ok",
            "woke": false,
            "swarm_id": swarm_id,
            "member": member,
        })),
        Ok(Err(e)) => error_json(e.to_string()),
        Err(e) => error_json(format!("board wait join error: {e}")),
    }
}

/// `POST /swarm/stall-check/{swarm_id}` — run one stall-detection pass.
///
/// Flags stale members on the board (their latest message → `stalled`) and
/// clears flags for members whose heartbeat resumed. Two stall signals:
/// heartbeat/snapshot freshness, and board silence while others wait
/// (`silent_secs`). Also reports rewake candidates — senders with unread
/// mentions older than `unread_stale_secs`. Self-healing: safe to call
/// repeatedly.
pub async fn stall_check_handler(
    State(conductor): State<ConductorState>,
    Path(swarm_id): Path<String>,
    body: Option<Json<StallBody>>,
) -> Json<serde_json::Value> {
    let StallBody {
        max_age_secs,
        silent_secs,
        unread_stale_secs,
    } = body.map(|b| b.0).unwrap_or_default();
    let cfg = crate::swarm_lifecycle::StallConfig {
        max_age_secs: max_age_secs.unwrap_or(DEFAULT_MAX_AGE_SECS),
        silent_secs: silent_secs.unwrap_or(300),
        unread_stale_secs: unread_stale_secs.unwrap_or(60),
    };

    let swarm_for_task = swarm_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        let c = conductor.blocking_lock();
        SwarmMonitor::new(c.store()).check_stalls_with_config(&swarm_for_task, &cfg)
    })
    .await;

    match result {
        Ok(Ok(report)) => Json(json!({
            "status": "ok",
            "swarm_id": swarm_id,
            "checked": report.checked,
            "stalled": report.stalled.iter().map(|s| json!({
                "worker_id": s.worker_id,
                "name": s.name,
                "age_secs": s.age_secs,
                "reason": format!("{:?}", s.reason).to_lowercase(),
                "waiters": s.waiters,
            })).collect::<Vec<_>>(),
            "resumed": report.resumed,
            "rewake": report.rewake.iter().map(|r| json!({
                "member": r.member,
                "stale_unread": r.stale_unread,
                "oldest_age_secs": r.oldest_age_secs,
            })).collect::<Vec<_>>(),
        })),
        Ok(Err(e)) => error_json(e.to_string()),
        Err(e) => error_json(format!("stall check join error: {e}")),
    }
}

/// `POST /swarm/finish/{swarm_id}` — end the run after verifier sign-off.
///
/// Releases riod allocations tagged with the run purpose (when a riod socket is
/// configured) and posts a terminal board message. Refuses cleanly without
/// sign-off; riod release errors are reported, never fatal. Each allocation is
/// released under its own owner identity, so no `client_id` needs to be supplied.
pub async fn finish_swarm_handler(
    State(conductor): State<ConductorState>,
    Path(swarm_id): Path<String>,
) -> Json<serde_json::Value> {
    let swarm_for_task = swarm_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        let c = conductor.blocking_lock();
        swarm_finish(c.store(), &swarm_for_task, c.riod_checker().client())
    })
    .await;

    match result {
        Ok(Ok(report)) => Json(json!({
            "status": "ok",
            "swarm_id": swarm_id,
            "signed_off": report.signed_off,
            "released": report.released,
            "release_errors": report.release_errors.iter().map(|(id, err)| json!({
                "allocation_id": id,
                "error": err,
            })).collect::<Vec<_>>(),
            "terminal_message_id": report.terminal_message_id,
        })),
        Ok(Err(e)) => error_json(e.to_string()),
        Err(e) => error_json(format!("swarm finish join error: {e}")),
    }
}

/// `GET /swarm/unread/{swarm_id}/{member}` — messages addressed to a member
/// that they have not read yet (Phase D.1, pi-swarm unread parity).
///
/// "Addressed" = the post text @mentions the member (crabjar has no explicit
/// recipient list, spec §2.2). The read cursor is persistent per (swarm,
/// member): it survives conductor restarts and member restarts.
pub async fn unread_handler(
    State(conductor): State<ConductorState>,
    Path((swarm_id, member)): Path<(String, String)>,
) -> Json<serde_json::Value> {
    let (swarm_for_task, member_for_task) = (swarm_id.clone(), member.clone());

    let result = tokio::task::spawn_blocking(move || {
        let c = conductor.blocking_lock();
        let router = crate::board_router::BoardRouter::new(c.store());
        router.unread_for(&swarm_for_task, &member_for_task)
    })
    .await;

    match result {
        Ok(Ok(messages)) => Json(json!({
            "status": "ok",
            "swarm_id": swarm_id,
            "member": member,
            "messages": messages,
            "count": messages.len(),
        })),
        Ok(Err(e)) => error_json(e.to_string()),
        Err(e) => error_json(format!("board unread join error: {e}")),
    }
}

/// `POST /swarm/read/{swarm_id}/{member}` — ack everything currently on the
/// board for a member (pi-swarm `markRead` at the latest seq). Returns the
/// new cursor; subsequent unread reads start after it.
pub async fn mark_read_handler(
    State(conductor): State<ConductorState>,
    Path((swarm_id, member)): Path<(String, String)>,
) -> Json<serde_json::Value> {
    let (swarm_for_task, member_for_task) = (swarm_id.clone(), member.clone());

    let result = tokio::task::spawn_blocking(move || {
        let c = conductor.blocking_lock();
        let router = crate::board_router::BoardRouter::new(c.store());
        router.mark_read(&swarm_for_task, &member_for_task)
    })
    .await;

    match result {
        Ok(Ok(cursor)) => Json(json!({
            "status": "ok",
            "swarm_id": swarm_id,
            "member": member,
            "cursor": cursor,
        })),
        Ok(Err(e)) => error_json(e.to_string()),
        Err(e) => error_json(format!("board read-ack join error: {e}")),
    }
}

/// `POST /swarm/signoff/{swarm_id}` — verifier signs off the run (spec §4.4).
///
/// Marks the referenced board message `signed_off`. The store enforces the
/// gate atomically: only an *active* message from a *verifier* on this swarm
/// qualifies; anything else returns an error. This is the state `swarm_finish`
/// requires (via `swarm_wait`) before it will release resources — without a
/// sign-off, finish refuses cleanly.
pub async fn signoff_handler(
    State(conductor): State<ConductorState>,
    Path(swarm_id): Path<String>,
    body: Json<SignoffBody>,
) -> Json<serde_json::Value> {
    let message_id = body.0.message_id;
    let swarm_for_task = swarm_id.clone();
    let message_for_task = message_id.clone();

    let result = tokio::task::spawn_blocking(move || {
        let c = conductor.blocking_lock();
        c.store()
            .sign_off_message(&swarm_for_task, &message_for_task)
    })
    .await;

    match result {
        Ok(Ok(true)) => Json(json!({
            "status": "ok",
            "signed_off": true,
            "swarm_id": swarm_id,
            "message_id": message_id,
        })),
        Ok(Ok(false)) => error_json(format!(
            "message {message_id} is not an active verifier message on swarm {swarm_id} — cannot sign off"
        )),
        Ok(Err(e)) => error_json(e.to_string()),
        Err(e) => error_json(format!("signoff join error: {e}")),
    }
}
