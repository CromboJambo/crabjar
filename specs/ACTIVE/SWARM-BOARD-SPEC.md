# Swarm Board Layer for crabjar-conductor (Rust reimplementation of pi-swarm protocol)

Status: Spec — shared message board + multi-agent coordination layer in crabjar-conductor
Scope: New `board` module in crabjar-conductor; SQLite persistence for board messages; role-based coordination (coordinator / worker / verifier)
Prerequisites: Phase 0-2 conductor complete (goal decomposition, task assignment, SQLite `StateStore`, structured handoffs); pi-swarm protocol extracted from README (Node.js reference, Apache-2.0)

## §0 Problem Statement

pi-swarm coordinates a local team of agents on a shared message board: a coordinator proposes a team plan, workers post to the board with @mention wake routing, a verifier checks the work, and the coordinator ends the run with `swarm_finish` after verifier sign-off. Each member is isolated in a git worktree on branch `swarm/<run-id>/main`; the verifier runs in a detached checkout. A stall-detection monitor flags stalled members. Board + artifacts persist under `.pi/swarms/<run-id>/`.

pi-swarm is a Node.js Pi extension (Pi 1.9+, Node 22.19+). For fleet use, this coordination pattern must be reimplemented in Rust inside crabjar-conductor, persisting to the existing SQLite state store, so the board survives across sessions and machines.

crabjar-conductor currently has goal decomposition, task assignment (`assign_task`), structured handoffs (guard `HandoffEnvelope`), and SQLite persistence (`StateStore`), but no shared message board layer. Agents coordinate via handoff envelopes, but there is no live shared board for parallel multi-agent work.

## §1 Design Principles

1. **Board as coordination substrate, not ownership.** The conductor maintains the board (shared message store) but each worker still owns its local worktree/checkout. The conductor never directly executes worker work — it routes messages and wakes.

2. **Reuse existing persistence.** The board layer extends the existing SQLite `StateStore` with a `board_messages` table rather than reinventing persistence. Append-only, reconcilable (mirrors riod's append-only ledger philosophy).

3. **Role-based routing.** coordinator / worker / verifier roles map to existing conductor task types and `TaskStatus` lifecycle (`Pending → Assigned → Running → Completed/Failed`). @mention wake routing maps to conductor's task assignment + heartbeat mechanism.

4. **Run-id isolation.** Each swarm run gets a `run_id`; board + artifacts persist under a run-scoped namespace (mirroring pi-swarm's `.pi/swarms/<run-id>/`). The run_id is the FK key joining board messages to tasks.

5. **Stall detection.** A monitor flags stalled members, using conductor's existing `WorkerResources::is_fresh()` + heartbeat cadence. A member that misses heartbeats or goes stale is flagged and can be woken or stopped (`/swarm stop [@member]`).

6. **Reuse patterns, don't reinvent.** The board layer reuses `TaskSpec`, `TaskResources`, `Task`, `TaskStatus`, `StateStore` rather than inventing new coordination primitives. (crabjar philosophy: slow and steady, incremental adoption, explicit over implicit.)

## §2 Architecture

```
┌─────────────────────────────────────────────────────────┐
│                    crabjar-conductor                     │
│  ┌──────────┐  ┌──────────┐  ┌──────────┐               │
│  │ Board    │  │ Role     │  │ Stall    │               │
│  │ Store    │  │ Router   │  │ Monitor  │               │
│  └────┬─────┘  └────┬─────┘  └────┬─────┘               │
└───────┼─────────────┼─────────────┼─────────────────────┘
        │             │             │
   SQLite board    task assign   heartbeat/fresh
        │             │             │
    ┌───▼───┐     ┌───▼───┐     ┌───▼───┐
    │ board_│     │worker │     │worker │
    │messages│    │work- │     │heart- │
    └───────┘     └───────┘     └───────┘
```

### 2.1 Roles

| Component | Responsibility | Mapped conductor primitive |
|-----------|---------------|---------------------------|
| **coordinator** | Proposes team plan, assigns tasks, ends run with `swarm_finish` after verifier sign-off | `Goal` decomposition + `assign_task` |
| **worker** | Executes assigned task in isolated worktree, posts to board with @mention | `Task` + `TaskStatus::Assigned/Running` |
| **verifier** | Checks worker work in detached checkout, signs off | `Task` + `TaskStatus::Completed` review |

### 2.2 Board message schema (UNVERIFIED — confirm against pi-swarm src/)

The README gives the protocol shape but not the exact wire format. pi-swarm is Node.js; the Rust reimplementation must define its own schema. Draft (to be confirmed):

```json
{
  "run_id": "run-abc123",
  "member": "worker-1",
  "role": "worker",
  "post": "message text (≤ 4000 chars)",
  "mention": "@worker-2",
  "timestamp": "2026-12-19T21:00:00Z"
}
```

Board limits from pi-swarm README: `maxLen` 4000 chars, `minPostGapS` 5, `maxPosts` 40. Settings: `maxActiveTurns`, `budgetUsd`, `timeLimitMinutes`, `warnMinutes`, `finalMinutes`, `keepGoing`.

### 2.3 Wake routing modes — ✅ implemented (`board_router.rs`)

- **mention**: `@mention` routes a wake to a specific member (the pi-swarm default). Parsing: whitespace-delimited tokens starting with `@`, chars `[A-Za-z0-9_-]`; trailing sentence punctuation (`. , ; : ! ? )`) stripped so `@bob,` resolves; `email@host` does not parse. Mentioned names resolve against registered workers by name (id-first, then name); unresolved names still yield a wake target — board members need not be fleet workers.
- **thread**: reply-in-thread routes to the sender of the most recent *other* message in the same thread (insertion order via `rowid` tiebreak). No `thread_id` → no wake.
- **channel**: broadcast to all members who have posted to the swarm, excluding the poster. Membership bootstraps from board history (`distinct_senders`) — no membership table in Phase B.

Maps to conductor's `assign_task` + heartbeat: a wake is an `assign_task` call that re-activates a stalled/waiting member. The router resolves *targets* only; the conductor layer decides the wake mechanism (explicit mode parameter — no inference, per explicit-over-implicit).

## §3 SQLite schema extension

New table `board_messages`, added to `StateStore::open` migrations alongside the existing `tasks`/`goals` tables (additive — no migration conflicts). **Implemented in Phase A** (`crates/crabjar/crabjar-conductor/src/state_store/board.rs`):

```sql
CREATE TABLE IF NOT EXISTS board_messages (
  id TEXT PRIMARY KEY,
  swarm_id TEXT NOT NULL,
  role TEXT NOT NULL,              -- 'coordinator' | 'worker' | 'verifier'
  sender_id TEXT NOT NULL,
  message TEXT NOT NULL,           -- ≤ 4000 chars (BOARD_MAX_POST_LEN, enforced in post_message)
  timestamp TEXT NOT NULL,         -- RFC3339
  thread_id TEXT,                  -- optional reply-in-thread routing
  status TEXT NOT NULL DEFAULT 'active'  -- 'active' | 'signed_off' | 'stalled'
);
CREATE INDEX IF NOT EXISTS idx_board_swarm ON board_messages(swarm_id, timestamp);
```

Naming diverges from the §2.2 draft by design (the spec mandates a Rust-defined schema): `run_id` → `swarm_id` (matches conductor's swarm terminology), `member` → `sender_id`, `post` → `message`. Two fields beyond the draft: `thread_id` (thread-mode wake routing, §2.3) and `status` (stall detection + verifier sign-off lifecycle, §4.3/§4.4). The draft's `mention` column is deferred to Phase B — mention wakes will either add the column or derive from message text at the routing layer.

This is append-only (mirrors riod ledger philosophy); status transitions are the only mutations. The `swarm_id` is the FK key joining board messages to `Task` rows (a task's goal/run scope filters its board messages).

## §4 Conductor-side logic

### 4.1 Board operations

- `post_message(run_id, member, post, mention)` → append to `board_messages`.
- `read_board(run_id, limit)` → recent messages (mirrors `/swarm board`).
- `swarm_wait(member)` → wait for a wake (mirrors pi-swarm's board wait).

Wake-wait is implemented two ways: `StateStore::swarm_wait` is the sign-off poll (verifier `signed_off` message or `None`); `BoardRouter::wait_for_wake(swarm_id, member, timeout, poll_interval)` is the blocking member-side wait — it polls for *new* posts and infers wake eligibility from content (@mention of the member / thread reply to the member's post / broadcast), returning the first waking post with its full routing. Contract: `Some` implies the waiting member appears in `wakes`. Stored messages carry no routing mode; receivers infer it (the poster's explicit `WakeMode` governs post-time routing only).

### 4.2 Role assignment — scoping convention (Phase B)

Maps to existing `TaskSpec`/`Task` assignment. coordinator/worker/verifier roles map to `TaskStatus` lifecycle. A coordinator task drives `Goal` decomposition; worker tasks are `Assigned`/`Running`; verifier tasks are `Completed` review.

**Swarm scope ≡ goal scope:** a swarm run is identified by its goal (`swarm_id ≡ goal.id`). The swarm's work plan is `list_tasks_for_goal(swarm_id)`; board messages for the run are `read_board(swarm_id, ..)`. This keeps `board_messages` FK-free against `tasks` while preserving the join path. Sign-off gate: only `BoardRole::Verifier` passes `can_sign_off()` (§4.4).

### 4.3 Stall detection — ✅ implemented (`swarm_lifecycle.rs`)

Monitor checks `WorkerResources::is_fresh(max_age_secs)` + heartbeat cadence. A member that misses heartbeats or whose snapshot goes stale is flagged. Conductor can then wake or stop (`/swarm stop [@member]`).

Implementation: `SwarmMonitor::check_stalls(swarm_id, max_age_secs)` checks every worker assigned to the swarm's tasks (members = distinct `task.worker_id` under goal scope). Stall reasons: `NoHeartbeat` / `HeartbeatStale` / `SnapshotStale`. Flagging is a board mutation — the member's latest message is marked `stalled`. The monitor is **self-healing**: re-running after a wake (heartbeat resumed) clears the flag (`mark_active`) and reports the member as `resumed`. Note: `resumed` is a board-state event — members with no board post have nothing to flag or clear.

### 4.4 swarm_finish lifecycle — ✅ implemented (`swarm_lifecycle.rs`)

Ends the run after verifier sign-off. Releases resources via riod (cross-repo: see riod `SWARM-FTW3-E2E-SPEC.md`). The conductor calls `resources.release` on each slot's allocation when the run ends.

Implementation: `swarm_finish(store, swarm_id, Option<&RiodClient>)`. Without sign-off → clean refusal (`signed_off: false`, no side effects). With sign-off → release phase discovers allocations via `riod.list_allocations()` filtered by **purpose tag convention** `swarm:<run-id>` (`swarm_purpose()`) — riod's ledger is the source of truth for allocations; the conductor tracks no allocation table. Each allocation is released under its **recorded owner** (`Allocation::client_id`), not a single caller-supplied id: riod enforces `allocation.client_id == client_id` on release, and swarm slots are owned by their allocating workers, so the purpose tag scopes cleanup to the run while the owner identity satisfies the ownership check. Release errors are collected in `FinishReport`, never fatal (fail-open, matching `RiodResourceChecker` philosophy); a missing client skips release but still closes the run. A terminal board message records the close (append-only audit trail).

### 4.5 HTTP API surface — ✅ implemented (`api/board.rs`)

JWT-protected routes (worker tokens from `/workers/login`), all following the crate's `spawn_blocking` + `blocking_lock` handler convention:

| Route | Purpose |
|-------|---------|
| `POST /swarm/board` | Post + resolve wakes in one call (`{swarm_id, role, sender_id, message, thread_id?, wake_mode?}`); pacing enforced with pi-swarm defaults |
| `GET /swarm/board/{swarm_id}?limit=N` | Recent messages, most recent first (N ≤ 500) |
| `GET /swarm/wait/{swarm_id}/{member}?timeout_secs=N&poll_ms=M` | Long-poll for a wake; server-side cap 60s (`MAX_WAIT_SECS`), workers re-poll after |
| `POST /swarm/stall-check/{swarm_id}` | One stall-detection pass (`{max_age_secs?}`, default 300); self-healing, safe to repeat |
| `POST /swarm/signoff/{swarm_id}` | Verifier signs off the run (`{message_id}`); store enforces the active-verifier gate atomically. Required before `/swarm/finish` will release resources (§4.4) |
| `POST /swarm/finish/{swarm_id}` | End run after sign-off; releases riod allocations via the conductor's configured socket, each under its recorded owner identity (no request body) |

Pacing (`minPostGapS`/`maxPosts`) is enforced at the routing layer (`BoardRouter::post_and_route*`, `PacingLimits` — pi-swarm defaults 5s/40); the raw store path stays unpaced for system records (terminal close messages) and migrations.

## §5 Implementation phases

### Phase A: Board store + schema — ✅ LANDED

1. ~~Add `board_messages` table to `StateStore` (SQLite migration).~~ Done (`state_store/mod.rs`).
2. ~~Implement `post_message` / `read_board` / `swarm_wait` operations.~~ Done (`state_store/board.rs`: also `mark_stalled`, `mark_signed_off`, `active_message_count`; errors via `BoardError`). Note: `swarm_wait` is a sign-off poll; the blocking member-side wait is `BoardRouter::wait_for_wake` (§4.1).
3. ~~Unit tests with `tempfile::tempdir()` fixtures~~ Done — 7 tests, all green.

### Phase B: Role routing + wake — ✅ LANDED

1. ~~Map coordinator/worker/verifier to `TaskSpec`/`Task` types.~~ Done via the swarm≡goal scoping convention (§4.2) + `BoardRole::can_sign_off()` gate.
2. ~~Implement @mention wake routing (mention/thread/channel modes).~~ Done (`board_router.rs`: `WakeMode`, `WakeTarget`, `parse_mentions`, `BoardRouter::post_and_route`/`route`; store additions `thread_messages`, `distinct_senders`).
3. ~~Integration test: coordinator assigns → worker wakes → posts to board.~~ Done — `integration_coordinator_assigns_worker_wakes_posts` walks goal→task→assign→mention wake→thread ack→complete→verifier sign-off→`swarm_wait`. 8 router tests green.

~~Deferred from Phase B: HTTP API surface for board endpoints; minPostGapS/maxPosts pacing enforcement; blocking `swarm_wait` semantics.~~ **All three landed** (§4.5 API surface, §6.1 pacing at the routing layer via `PacingLimits`, §4.1 `wait_for_wake`).

### Phase C: Stall detection + swarm_finish — ✅ LANDED (in-process + socket E2E; ftw3 real-daemon interop validated, §6.3)

1. ~~Implement stall monitor using `WorkerResources::is_fresh()` + heartbeat.~~ Done (`SwarmMonitor::check_stalls`, self-healing flag/clear cycle).
2. ~~Implement `swarm_finish` lifecycle (verifier sign-off → resource release via riod).~~ Done (purpose-tag convention `swarm:<run-id>`, fail-open release, terminal board record).
3. ~~E2E test: full swarm run end-to-end~~ In-process E2E done (`e2e_full_swarm_lifecycle`: decompose → assign → board → wakes → mid-run stall → wake recovery → sign-off → finish). **Socket-level E2E done** (`tests/swarm_e2e.rs`: mock riod daemon over a real unix socket — `swarm_finish` discovers and releases exactly the run-tagged allocations, server-side release recording confirms; fail-open path covered). **ftw3 real-daemon interop validated (§6.3):** a RAM-only `swarm:<run-id>` allocation was created, listed, and released against ftw3's live riod with baseline workloads preserved. This surfaced a release-ownership bug — conductor released with a single caller `client_id` while riod enforces `allocation.client_id == client_id` — fixed to release each allocation under its recorded owner (§4.4); the socket E2E mock now enforces ownership so the regression cannot recur.

## §6 Testing strategy

### 6.1 Unit tests

- `board_messages` schema migration (SQLite)
- `post_message` / `read_board` operations
- role mapping (coordinator/worker/verifier → TaskStatus)
- board limits enforcement: maxLen 4000 ✅ enforced in `post_message` (`BOARD_MAX_POST_LEN`, char-count based). minPostGapS 5 / maxPosts 40 ✅ enforced at the routing layer (`BoardRouter::check_pacing`, per-sender per-swarm, `PacingLimits` defaults = pi-swarm; store path unpaced for system records). Tests: rapid-repeat rejection, post-after-gap, sender budget, per-swarm isolation.

### 6.2 Integration tests

- coordinator + workers + verifier mock run
- @mention wake routing (mention/thread/channel)
- stall detection flagging
- `swarm_finish` resource release — ✅ over a real unix socket (`tests/swarm_e2e.rs`, mock riod daemon speaking the `{success, data}` JSON-RPC contract; note: the mock needs a read timeout because the client keeps its write side open until it has the response)
- blocking wake-wait (mention / thread-reply / broadcast / addressed-to-others / timeout — 5 tests via two store connections on one db file, since `StateStore` is not `Sync`)

### 6.3 Manual fleet test — ✅ core paths validated (jambo HTTP board layer + ftw3 real-riod interop)

- **Board layer over HTTP** ✅ — an isolated conductor on jambo (prod :8091 untouched) exercised the full §4.5 surface: worker register → authenticated post → pacing rejection (5s gap) → `read_board` → sign-off gate (valid + bogus-id refusal) → finish refusal without sign-off → finish success after verifier sign-off (`terminal_message_id`) → board state (`SignedOff` + coordinator close). 12/12 checks.
- **Board persists to SQLite** ✅ — `board_messages` holds the run's worker / verifier(`signed_off`) / coordinator-close rows.
- **Real riod interop on ftw3** ✅ — a RAM-only allocation tagged `swarm:<run-id>` was created, listed, and released against ftw3's live daemon using the exact JSON-RPC ops `swarm_finish` performs (`resources.list` / `resources.release`); baseline workloads (strata-ftw3, llama-server-ftw3-cpu) preserved. Custom `swarm:` purpose accepted with no policy gate; `gpus:[]` requests zero GPUs (no preemption risk to the GPU-bound strata workload).
- **`swarm_finish` releases slots** ✅ — conductor release logic over a real unix socket against an ownership-enforcing mock (`tests/swarm_e2e.rs`); real riod accepts a release presented under the allocation's owner identity. This validation surfaced the client_id-ownership bug (single caller id vs riod's per-allocation owner check) — fixed in §4.4 and now guarded by the mock.
- A literal conductor-on-ftw3 finish→release in one process is validated by composition (board flow + release logic + real-daemon interop above); an in-fleet run remains an optional deeper smoke test.

## §7 Open questions

1. **Wire format (UNVERIFIED):** pi-swarm is Node.js; exact message schema needs source inspection (`pi-swarm/src/`). The README gives protocol shape but not wire details. The Rust reimplementation must define its own schema and confirm against pi-swarm source. → Mark as UNVERIFIED; do not invent wire fields.

2. **Board persistence scope:** Does the board persist per-machine or fleet-wide? Current design: per-`run_id`, per-machine SQLite. Fleet-wide board would require a conductor-side aggregation (see riod fleet spec).

3. **Verifier isolation:** Verifier runs in a detached checkout — how does this map to conductor's container/worktree model (`TaskSpec::image`/`command`)? The detached checkout is a separate sandbox; conductor must scope it separately from worker worktrees.

## Appendix A: Relationship to pi-swarm protocol

pi-swarm (Node.js, Apache-2.0) protocol details extracted from README:

- Commands: `/swarm <goal>`, `/swarm board` (alt+s), `/swarm triage` (alt+t), `/swarm status`, `/swarm stop [@member]`.
- Persistence: `.pi/swarms/<run-id>/` (board + files).
- Roles: coordinator + workers + verifier.
- Isolation: git worktree per member on branch `swarm/<run-id>/main`; verifier in detached checkout.
- Stall monitor flags stalled members.
- `swarm_finish` ends run after verifier sign-off.

This spec reimplements the protocol in Rust inside crabjar-conductor for fleet use. The wire format is UNVERIFIED against pi-swarm source; confirm before implementing.

## Appendix B: Relationship to riod

Board persistence to the riod ledger is a cross-repo concern. The conductor's `swarm_finish` releases slot allocations via riod (`resources.release`). **Allocation tagging convention:** swarm runs allocate with `purpose = "swarm:<run-id>"` (`swarm_purpose()`), so finish discovers exactly the run's slots via `list_allocations()` — no conductor-side allocation table. See riod `SWARM-WORKLOAD-SPEC.md` (4-slot server profile) and `SWARM-FTW3-E2E-SPEC.md` (conductor→riod→board integration validation on ftw3).

## Appendix C: Constraints (per crabjar AGENTS.md)

- Git remote: `git@github.com:CromboJambo/crabjar.git` — never switch to HTTPS on push failures.
- CI: no `just` dependency on GitHub runners; inline bash commands.
- CI: pre-built binaries for tools, never `cargo install`.
- Philosophy: slow and steady, incremental adoption, explicit over implicit, reuse patterns don't reinvent.