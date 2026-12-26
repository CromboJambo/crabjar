# Swarm Board Layer for crabjar-conductor (Rust reimplementation of pi-swarm protocol)

Status: Spec — shared message board + multi-agent coordination layer in crabjar-conductor
Scope: New `board` module in crabjar-conductor; SQLite persistence for board messages; role-based coordination (coordinator / worker / verifier)
Prerequisites: Phase 0-2 conductor complete (goal decomposition, task assignment, SQLite `StateStore`, structured handoffs); pi-swarm protocol extracted from README (Node.js reference, Apache-2.0) and **verified against source** (`huggingface/pi-swarm@1159f9b`, §2.2)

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

### 2.2 Board message schema — ✅ VERIFIED against pi-swarm source

Verified against `huggingface/pi-swarm@1159f9b` (`src/types.ts`, `src/board/store.ts`, `src/board/mentions.ts`, `src/policy.ts`). The README-derived draft that previously lived here was wrong on nearly every field; the actual wire format is a JSONL append to `.pi/swarms/<run-id>/board.jsonl` (the controller is the only writer; members reach the board through a socket server):

```ts
interface BoardEntry {
  seq: number;                          // monotonic per-run sequence, from 1
  ts: number;                           // epoch millis (Date.now)
  from: MemberId | "system" | "user";
  to: MemberId[];                       // explicit recipients (@ stripped, roster-validated at post time)
  kind: PostKind;                       // "brief" | "result" | "message" | "system" | "alert"
  text: string;                         // trimmed
  ref?: number;                         // seq this post answers/refers to (thread chain)
  wake?: MemberId[];                    // present only when wake rules reach beyond `to`
}
```

No `run_id` field (per-run file), no role on entries (roles live in `plan.json`/`members.json`), threading is a `ref` chain rather than a thread id, timestamps are epoch millis. The Rust schema (§3) diverges from this by design — the spec mandates a Rust-defined SQLite schema — but the deltas below are the ones that carry behavioral weight.

Board limits (verified in `policy.ts` / `store.ts::checkRules`): `maxLen` measured on **trimmed** text, `minPostGapS` per member since their last post, `maxPosts` per member per run — and gap/budget **exclude `brief` posts** (controller briefs/alerts are not pacing-checked). Settings: `maxActiveTurns`, `budgetUsd`, `timeLimitMinutes`, `warnMinutes`, `finalMinutes`, `keepGoing`.

#### Verified divergences (pi-swarm vs crabjar conductor)

| Aspect | pi-swarm (verified) | crabjar conductor | Verdict |
|--------|--------------------|-------------------|---------|
| Storage | JSONL append, per-run dir | SQLite `board_messages`, append-only | By design (§3) |
| Threading | `ref` seq chain; root resolved through reply-of-reply links (`threadRoot`) | `thread_id` column + rowid order | Divergent mechanism, same class |
| Thread wake | When `wake:["thread"]`: **everyone** in the ref-chain thread | Whole-thread: every distinct *other* sender in `thread_id` (Phase D.4) | Parity — mechanisms differ (`ref` chains vs `thread_id`) |
| Recipients | Explicit `to[]` validated against roster + parsed mentions | Explicit `recipients` JSON column + parsed mentions, union-deduped (Phase D.3); no roster validation (no membership table) | Parity minus roster validation |
| Wake modes | Board-level **additive** config `wake: WakeOn[]` (default mention-only; `thread`/`channel` *add* wakers on top of mentions) | Per-post exclusive `WakeMode` parameter | Divergent — explicit-over-implicit (§1.6), but pi-swarm modes compose |
| Mention parsing | Fenced + inline code stripped first; **roster-only** (`@unknown` never wakes); `[a-z][\w-]*` after a non-word/`@`/`.`/`/`/`-` char; case-insensitive roster match | Whitespace-delimited tokens, trailing punctuation stripped; code stripped first (Phase D.2); unresolved names still yield a wake target | Open resolution is intentional (board members need not be fleet workers); code stripping landed Phase D.2 — remaining delta: name charset + roster filtering |
| Pacing | maxLen/gap/budget per member, briefs exempt | Routing-layer pacing, system records unpaced via raw store path | Equivalent |
| Read model | **Persistent per-member cursors** + unread tracking; posting does not advance the author's own cursor; monitor retries wakes for parked members with stale unread mentions (`rewake`) | Persistent per-member cursors (`board_cursors`, Phase D.1) + `unread_for`/`mark_read`; stall check reports rewake candidates (Phase D.5); long-poll still stateless | Mostly parity — automatic wake retry remains a conductor-layer decision (§2.3) |
| Monitor signals | Board silence >5min **while others wait on the member** (`waitersFor`), ≥3 identical failing tool calls, unread mention >2min; at most one alert per stable blocker key; whole-swarm idle stall attributed to coordinator | Heartbeat/snapshot freshness + board silence while others wait (`BoardSilent`, Phase D.5) + rewake candidates from stale unread | Mostly parity — remaining gaps: repeated-failing-tool-call signal (needs tool telemetry), one-alert-per-blocker-key dedup, whole-swarm idle stall |
| `monitor` member | Special roster member woken **only** when explicitly addressed in `to` | Not modeled | Gap (minor) |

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
  status TEXT NOT NULL DEFAULT 'active',  -- 'active' | 'signed_off' | 'stalled'
  recipients TEXT                  -- JSON array of explicit recipient names (Phase D.3, pi-swarm `to[]`); NULL = none
);
CREATE INDEX IF NOT EXISTS idx_board_swarm ON board_messages(swarm_id, timestamp);
```

Naming diverges from the pi-swarm wire format (§2.2) by design (the spec mandates a Rust-defined schema): `from` → `sender_id`, `text` → `message`, epoch-millis `ts` → RFC3339 `timestamp`. Five fields beyond pi-swarm: `swarm_id` (run scoping in one shared SQLite db instead of per-run files), `role` (denormalized onto the message; pi-swarm keeps roles in `plan.json`/`members.json`), `thread_id` (reply-in-thread routing; pi-swarm threads via `ref` seq chains, §2.2 divergences), `status` (stall detection + verifier sign-off lifecycle, §4.3/§4.4), and `recipients` (explicit `to[]`, Phase D.3 — JSON array column; unlike pi-swarm, unvalidated against a roster because crabjar boards have no membership table). Mention wakes derive recipients from message text at the routing layer (§2.3, Phase B); explicit recipients join that set (Phase D.3). Read cursors live in a separate table (`board_cursors`, Phase D.1), keyed by each message's `seq` (its `rowid`, monotonic per table).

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

**Phase D.5 board-activity signals** (`check_stalls_with_config(swarm_id, &StallConfig)`, pi-swarm `MonitorRules` parity): a second stall signal flags `BoardSilent` — heartbeat-fresh workers whose latest board post is older than `silent_secs` (default 300 = pi-swarm `silentMs`) *while other members' latest posts @mention them* (`waiters_for`, pi-swarm `waitersFor`). The report also carries `rewake` candidates: members (board senders ∪ assigned workers, by id and name) with unread mentions older than `unread_stale_secs` (default 60 = pi-swarm `unreadMs`) — the conductor layer decides the wake mechanism. Flags remain self-healing: a pass where neither signal fires clears them. Not ported: pi-swarm's repeated-failing-tool-call signal (needs tool telemetry the conductor does not capture).

### 4.4 swarm_finish lifecycle — ✅ implemented (`swarm_lifecycle.rs`)

Ends the run after verifier sign-off. Releases resources via riod (cross-repo: see riod `SWARM-FTW3-E2E-SPEC.md`). The conductor calls `resources.release` on each slot's allocation when the run ends.

Implementation: `swarm_finish(store, swarm_id, Option<&RiodClient>)`. Without sign-off → clean refusal (`signed_off: false`, no side effects). With sign-off → release phase discovers allocations via `riod.list_allocations()` filtered by **purpose tag convention** `swarm:<run-id>` (`swarm_purpose()`) — riod's ledger is the source of truth for allocations; the conductor tracks no allocation table. Each allocation is released under its **recorded owner** (`Allocation::client_id`), not a single caller-supplied id: riod enforces `allocation.client_id == client_id` on release, and swarm slots are owned by their allocating workers, so the purpose tag scopes cleanup to the run while the owner identity satisfies the ownership check. Release errors are collected in `FinishReport`, never fatal (fail-open, matching `RiodResourceChecker` philosophy); a missing client skips release but still closes the run. A terminal board message records the close (append-only audit trail).

### 4.5 HTTP API surface — ✅ implemented (`api/board.rs`)

JWT-protected routes (worker tokens from `/workers/login`), all following the crate's `spawn_blocking` + `blocking_lock` handler convention:

| Route | Purpose |
|-------|---------|
| `POST /swarm/board` | Post + resolve wakes in one call (`{swarm_id, role, sender_id, message, thread_id?, recipients?, wake_mode?}`); pacing enforced with pi-swarm defaults; `recipients` join the mode's wake set (Phase D.3) |
| `GET /swarm/board/{swarm_id}?limit=N` | Recent messages, most recent first (N ≤ 500); each message carries its `seq` (rowid cursor key) |
| `GET /swarm/unread/{swarm_id}/{member}` | Messages @mentioning the member after their persistent read cursor (Phase D.1) |
| `POST /swarm/read/{swarm_id}/{member}` | Ack everything currently on the board for the member; returns the new cursor (pi-swarm `markRead`) |
| `GET /swarm/wait/{swarm_id}/{member}?timeout_secs=N&poll_ms=M` | Long-poll for a wake; server-side cap 60s (`MAX_WAIT_SECS`), workers re-poll after |
| `POST /swarm/stall-check/{swarm_id}` | One stall-detection pass (`{max_age_secs?, silent_secs?, unread_stale_secs?}`, defaults 300/300/60); self-healing, safe to repeat. Response: `stalled` (with `waiters` for `BoardSilent`), `resumed`, `rewake` candidates (§4.3 Phase D.5) |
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

### Phase D: parity gaps from wire-format verification — items 1–2 LANDED, 3–5 PROPOSED

Surfaced by verifying §2.2 against pi-swarm source. Ordered by agent-value, not effort:

1. ~~**Persistent read cursors + unread tracking.**~~ **LANDED** — `board_cursors(swarm_id, member, last_seq)` table (cursor key = `board_messages.rowid`, exposed as `BoardMessage.seq`; monotonic upsert, never regresses). Store ops: `mark_board_read` / `board_cursor` / `messages_since` / `swarm_max_seq` (`state_store/board_cursors.rs`). Router ops: `unread_for` (code-aware addressing from item 2; explicit recipients count as addressed since item 3) + `mark_read` (ack-all). HTTP: `GET /swarm/unread/{swarm_id}/{member}` + `POST /swarm/read/{swarm_id}/{member}` (§4.5). pi-swarm's `rewake` landed with item 5 (stall-check reports rewake candidates; the conductor layer decides the wake).
2. ~~**Code-block-aware mention parsing.**~~ **LANDED** — `strip_code` in `board_router.rs` removes fenced ``` blocks (unclosed fence eats to end of text, mirroring pi-swarm's `(```|$)` alternative) and per-line single-backtick spans before `parse_mentions` tokenizes; unmatched backticks stay literal. Applies everywhere mentions are parsed (routing + wake eligibility + unread addressing). 6 tests incl. routing-level wake assertion.
3. ~~**Explicit recipients (`to[]`).**~~ **LANDED** — `recipients` JSON column on `board_messages` (idempotent ALTER migration) + `post_message_with_recipients` / `post_and_route_to`; routing wakes the union of explicit recipients and parsed mentions (`addressed_names`, deduped, mentions first), orthogonal to wake mode per pi-swarm semantics; `unread_for` counts recipients as addressed. Unlike pi-swarm: no roster validation (crabjar boards have no membership table — unresolved names still yield wake targets). 4 tests.
4. ~~**Whole-thread wake.**~~ **LANDED** — `route_thread` wakes every distinct *other* sender in the thread (was: most recent other sender); `wake_eligibility` extended to match (any participant, not just the latest sender), so `wait_for_wake` stays consistent with routing. 2 tests incl. older-participant wake.
5. ~~**Board-activity stall signals.**~~ **LANDED** — `StallConfig` (pi-swarm `MonitorRules` parity: `silent_secs` 300, `unread_stale_secs` 60) drives `check_stalls_with_config`: second stall signal `BoardSilent` = heartbeat-fresh + board silence while others wait (`waiters_for`, pi-swarm `waitersFor`, over `latest_messages` per sender); `rewake` report = senders ∪ assigned workers (id + name) with unread mentions past the staleness window (`stale_unread`, built on Phase D.1 cursors). Waiter/rewake queries live in `board_waiters.rs` (500 LoC gate; inherent-impl split like `state_store`). Stall-check API takes the new windows and returns `waiters` + `rewake`. 4 new tests (flag + self-heal, rewake-until-acked, waiter latest-post semantics, threshold/cursor). Not ported: repeated-failing-tool-call signal (needs tool telemetry).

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

1. ~~**Wire format (UNVERIFIED):**~~ **RESOLVED 2026-12-25** — verified against `huggingface/pi-swarm@1159f9b` source (`src/types.ts`, `src/board/store.ts`, `src/board/mentions.ts`, `src/policy.ts`). Actual wire format recorded in §2.2 with a verified divergence table; parity gaps queued as Phase D candidates (§5). The Rust schema (§3) stands as designed — the README-derived draft it replaced was wrong, but no crabjar code depended on the draft's fields.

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

This spec reimplements the protocol in Rust inside crabjar-conductor for fleet use. The wire format is **verified** against pi-swarm source (`huggingface/pi-swarm@1159f9b`, 2026-12-25) — see §2.2 for the actual schema and the divergence table; remaining parity gaps are Phase D candidates (§5).

## Appendix B: Relationship to riod

Board persistence to the riod ledger is a cross-repo concern. The conductor's `swarm_finish` releases slot allocations via riod (`resources.release`). **Allocation tagging convention:** swarm runs allocate with `purpose = "swarm:<run-id>"` (`swarm_purpose()`), so finish discovers exactly the run's slots via `list_allocations()` — no conductor-side allocation table. See riod `SWARM-WORKLOAD-SPEC.md` (4-slot server profile) and `SWARM-FTW3-E2E-SPEC.md` (conductor→riod→board integration validation on ftw3).

## Appendix C: Constraints (per crabjar AGENTS.md)

- Git remote: `git@github.com:CromboJambo/crabjar.git` — never switch to HTTPS on push failures.
- CI: no `just` dependency on GitHub runners; inline bash commands.
- CI: pre-built binaries for tools, never `cargo install`.
- Philosophy: slow and steady, incremental adoption, explicit over implicit, reuse patterns don't reinvent.