# Repository Guidelines

## Project Scope

**In scope:** The tooling layer agents want to use instead of boring Python tools. Structured Rust tools (guard, memory, orchestrator, analysis toolkit) consumed by any agent through CLI JSON, MCP, or SSE. Dual-mode: infrastructure layer for agents with their own harness (Hermes, Codex, rig), and fallback runtime for agents without one. The flywheel: great Rust tools → agents use them → telemetry captures how → that data trains better agents → repeat.

**Not in scope:**
- LLM inference engine (that's pesti/llm-workspace)
- Infrastructure-as-code / machine provisioning (that's home-lab/mirror-lab)
- Fleet monitoring/orchestration (that's herdr)
- Educational content for users (that's user_coarses)
- Personal responsibility scheduling (that's Agendarator)

## Build & Test

Use `just` for workflows:

- `just check`: `cargo check --workspace`
- `just build`: `cargo build -p crabjar`
- `just run state list`: `cargo run -p crabjar -- state list` (args replaceable)
- `just test`: `cargo test --workspace`
- `just clean`: removes build artifacts

Narrow scope: `just test-crate <dir>` / `just check-crate <dir>` / `just clippy-crate <dir>` — pass a crate *directory* (e.g. `guard`, `host/host-core`). These resolve the package name at runtime; bare `cargo test -p guard` fails because the package is `crabjar-guard` (ADR-004: the glass).

## Build Reproducibility

Crabjar enforces deterministic builds via `just reproducible-build`:

1. **Dependency pinning**: Cargo.lock is version-controlled and verified with `cargo update --locked` (fails if lockfile drifts from Cargo.toml)
2. **Deterministic compilation**: `CARGO_INCREMENTAL=0` disables incremental cache; `RUSTFLAGS="-C target-cpu=native"` pins CPU feature set
3. **CI gate**: The `reproducible-build` job runs on every push/PR — fails if the build is non-deterministic or lockfile is out of date

**What this guarantees:** Building the same commit twice produces byte-identical binaries (same toolchain, same OS). It does *not* guarantee cross-platform reproducibility — different OSes/compilers will produce different artifacts.

## CLI Output Contract

All command responses are structured JSON on stdout:

- Success: `"success": true`
- Error: `"success": false`, `"error"` string, `"usage"` array
- `workspace status` returns `"workspace": null` when `.crabjar_config.toml` is missing or malformed
- `knowledge` subcommands return structured fields (`rows`, `events`, `docs`, `ids`) — no plain-text summaries

Every derived output must include a `doubt` block: `assumptions`, `blind_spots`, `last_validation`, `stale_after`.

## Architecture Overview

Crabjar is a Rust workspace. Discover the current member list from `Cargo.toml` — it's the source of truth.

Key subsystems:
- **`guard/`**: Execution gate, trust layers, scope isolation. The canonical example of the module-splitting convention.
- **`memory/`**: Agent-context SQLite storage + state-docs querier (`memory/src/state_docs/`).
- **`host/`**: 8 host crates (core, system, observe, agent, webview, mqtt, graph, screen).
- **`orchestrator/`**: Axum SSE server + unified inference backend (unsloth + llama-servers). Agents connect to persistent llama-servers on fleet machines; unsloth provides UI/capabilities on jambo. Model eviction/replacement supported — agents can swap loaded models based on bandwidth/context needs.
- **`zed-acp-bridge/`** + **`zed-acp-server/`**: Zed Agent Protocol bridge (Wasm + stdio).
- **`crabjar-architecture/`**: Mechanical dependency boundary enforcement (8-layer model).
- **`apps/teams/`**: Teams plugin (reference application).
- **`src/skill-*`**: Skill crates (script-runner, reference-store).

For crate-level details, use `ls` on the crate directory or read its `AGENTS.md`.

## Development Prioritization

Progress vs theater filter for crabjar development:

**The North Star:** Does this make crabjar's tools better for the agents that consume them? Agents are the customers — tool quality over agent UX. The flywheel (great tools → usage → telemetry → better agents) is the measure of progress.

**Priority order:**
1. **Tool quality** — structured output, reliability, speed. This is what makes agents choose crabjar over Python scripts.
2. **Observability** — telemetry isn't overhead, it's the learning signal. Capture how tools are used.
3. **Interoperability** — MCP, CLI JSON, SSE. Other harnesses need to consume these tools easily.
4. **Reliability** — guard, type safety, structured errors. The selling point against Python.

**For any tool/lib/MCP/API/feature asking for attention:**
1. Does an agent actually need this to do its job? If yes → progress. If no → theater.
2. Does this make a specific existing crabjar tool better/faster/more reliable? If yes → measure it. If no → theater.
3. Does this improve the telemetry/learning loop? If yes → progress. If no → lower priority.

**The filter isn't philosophical — it's:** What specific agent task is blocked or degraded without this? If you can't name it, it's theater.

## Data Ownership

The tooling record stays local on device and is the source of agent learning. Users own that data:

- **No cloud**: Nothing phones home. No analytics server, no "help us improve" checkbox, no opt-out needed because there's nothing to opt out of. The data either stays on the user's machine or goes where they explicitly send it (their own Unsloth instance, their own model, their choice).
- **Optional training**: If the user chooses to connect the pipeline to training, great. If not, observations just accumulate locally — a record of what happened, usable however they want. No pressure, no nudge.
- **Inspectable**: The record format is documented and stable — users work directly with it, not through opaque APIs.
- **Portable**: Export/import is first-class. Users move records between machines or share subsets without friction.
- **No lock-in**: No proprietary formats. If a user leaves crabjar, they take their data with them.

This isn't a privacy policy — it's an architectural constraint. Every feature that captures data must answer: can the user see it, change it, and take it? And the default answer to "does this send anything anywhere?" is no.

## The Glass (Abstraction Boundary)

The glass encloses crabjar's stable, depended-on substrate (guard, host-core, the exec pipeline); the concrete — integrations, wire representations, version-specific behavior — lives outside and is disposable. A good abstraction is one the outside can come and go through and the inside doesn't flinch.

- **Inside agents look out** (decisions flow out as data; never name a concrete from inside). **Outside agents look in** (report concrete results in as data; never mutate the contract from outside). Shouting the wrong way = coupling across the glass.
- **Naming:** `crabjar-*` = crabjar's own infrastructure; no prefix = an integration/abstraction over the outside world.
- Full principle + the `vm-bridge` anti-pattern: `specs/ADR-004`.

## Execution Pipeline

`crabjar exec` passes through: `request → guard → concierge → telemetry → outcome → trust update`.
Execution is opt-in via `.crabjar_config.toml` `tool_execution_enabled`. All actions require real provenance lookup. Pending actions persist to GuardDb.

## Agent Autonomy Constraints

- Never execute sudo commands — present as user-run actions
- Detection ≠ authorization: observer reports must not trigger execution
- Reversibility gating: destructive actions require user permission
- Commands requiring root access are categorical user-run only

## Naming Collision Pattern

Parameter names must match column names, not semantic intent. Semantic naming drift causes structural bugs: `provenance_id` parameter querying `source_id` column is a known bug that makes every downstream caller operate on the wrong column. Always verify parameter-to-column alignment before implementing deactivate, filter, or query functions.

## Coding Style

- `cargo fmt` before changes; `cargo clippy -- -D warnings`
- `snake_case` functions/variables/modules; `PascalCase` types/traits; `SCREAMING_SNAKE_CASE` constants
- `thiserror` for library errors; `?` propagation; no `unwrap()` outside tests

### Linting Discipline

- **Run clippy before every commit** — fix all warnings immediately. A warning today is a blocker tomorrow when CI runs `-D warnings`.
- **Dev vs CI linting**: In development, run `cargo clippy` (warnings only) for fast feedback. Reserve `-- -D warnings` for the pre-commit/CI check where you declare "this is clean enough to ship."
- **Understand your lint groups**: `[workspace.lints.clippy]` enables `all` as warnings; `pedantic` is currently allow-listed workspace-wide (2026-12-23 CI-alignment pass: ~350-warning debt inventory dominated by `cast_possible_truncation`, `uninlined_format_args`, `must_use_candidate`, `match_same_arms`). Ratchet policy: clean up per-crate (`cargo clippy --fix` for the mechanical lints first), then re-enable pedantic groups here — same grandfather-and-shrink pattern as `scripts/module-sizes-allowlist.txt`. If a pedantic lint is genuinely noisy for your API design patterns (e.g., `too_many_arguments`), add it to the allow list in `Cargo.toml` rather than fighting function-by-function with `#[allow(...)]`.
- **Never use `-D warnings` casually** — it's a gate, not a dev tool. It turns every clippy pedantic warning into an error and will block progress on unrelated work.

## Module Size Governance

**500 LoC rule**: No single `.rs` module may exceed 500 lines. This is a CI gate, not a suggestion.

Codex-core bloat is the anti-pattern Crabjar must avoid. When a module grows past 500 LoC, split by concern:

- **Types** → separate file (e.g., `types.rs` → `action.rs`, `trust.rs`, `memory_types.rs`)
- **Context structs** → separate file (e.g., `GateContext`)
- **Result types** → separate file (e.g., `GateResult`)
- **Config** → separate file (e.g., `RiskConfig`)
- **Risk lists** → separate file (e.g., `CommandRisk`)

Tooling: `just module-sizes` (report), `just module-sizes-check` (CI gate).

## Testing

- `#[test]` and `#[tokio::test]`; unit tests beside code under `#[cfg(test)]`
- CLI integration tests in `tests/cli.rs` using `std::process::Command`
- Filesystem fixtures: `tempfile::tempdir()`; never write into repository
- Test names: descriptive snake_case stating behaviour, e.g. `state_list_returns_json`

### Snapshot Testing (insta)

Crabjar uses [`insta`](https://docs.rs/insta/) for snapshot testing of structured output (CLI JSON responses, TUI message serialization). Snapshots live in `tests/snapshots/*.snap`.

**Updating baselines:** When you intentionally change CLI output or a data structure's serialized form:

```bash
INSTA_UPDATE=always cargo test --test snapshot_tests
git add tests/snapshots/
```

This regenerates the `.snap` files to match current output. **Review the diff before committing** — snapshots are regression guards, not auto-accepted.

**CI gate:** The `snapshot-review` job runs on every PR/commit and fails if any test produces a pending snapshot (i.e., output changed but baselines weren't updated). Never bypass this in CI.

```bash
# Local dry-run: see what would fail without updating
cargo insta test --review --test snapshot_tests
```

If you get `insta` not found, install it: `cargo install cargo-insta`.

## Drift Governance

`docs/project_map.md` stale after >7 days without modification. Divergence between documented structure and actual filesystem is a structural integrity concern.

### State-Doc Staleness (Three-Tier Thresholds)

State-docs use a graduated staleness model with three tiers:

| Tier | Age | Behavior |
|------|-----|----------|
| **Fresh** | < 7 days | Trusted content, no warnings |
| **Stale** | 7–14 days | Warning — content may have drifted from indexed state; `is_trustworthy` still true |
| **Expired** | 14–30 days | Untrustworthy without re-index; flag for regeneration |
| **Moldy** | > 30 days | Corroded beyond useful provenance; discarded unless additional context (annotations) added since last modification relative to reconstruction cost |

The `StalenessStatus` enum is defined in `memory/src/state_docs/models.rs`. Use `StateDocQuerier::staleness_status()` to compute it — this checks both age and whether annotations were added after the doc was last modified.

CLI: `crabjar state staleness <doc_name>` returns structured JSON with status, days_old, is_trustworthy, and warning fields.

## Zed Agent Protocol

- Zed agent servers require stdin/stdout JSON-RPC
- `zed-acp-bridge` (Wasm extension) + `zed-acp-server` (stdio binary)
- Wasm deps: `zed_extension_api`, `serde`, `uuid(js)` only
- `tokio` pulls `mio` (wasm incompatible); `rusqlite` pulls `libsqlite3-sys` (C compilation fails on wasm); `uuid` requires `js` feature; HTTP (axum) cannot be adapted to stdio

## Navigation

- **`docs/project_map.md`**: Structural map. Has its own freshness tracking (last audit date in Section 10). If >7 days old, treat as potentially stale.
- **`docs/agent_config.md`**: Agent philosophy and behavior guidelines.
- **`ROADMAP.md`**: Development priorities and completed phases.
- **`<crate>/AGENTS.md`**: Per-crate documentation.

### Document Freshness Protocol

These docs decay. Here's how to handle it:

1. **Always verify structure before trusting details**: Run `ls <path>` or `list_directory` before relying on documented file counts, module lists, or LoC numbers. The filesystem is the source of truth.

2. **Treat structural tables as hints, not contracts**: Module tables, workspace member lists, and file inventories are snapshots. They tell you *what existed when written*, not *what exists now*. Use them for patterns and conventions, not exact counts.

3. **When in doubt, discover**: `list_directory` > read a stale file listing. `grep` > rely on documented API surfaces. `cargo check` > trust a documented build command.

4. **Update on divergence**: If you discover the filesystem has diverged from the docs during a task, update the relevant section with a note about what changed. Don't wait for a scheduled audit.

> **Key principle**: The *conventions* in these docs matter more than the *inventory*. A module-splitting rule is useful forever. A specific file count is only useful for the next 7 days.

## Git & CI Rules

### Remote URL — SSH only, never change it

The git remote MUST stay as `git@github.com:CromboJambo/crabjar.git`. Never switch to HTTPS or modify the remote URL in response to push failures. Push failures are almost always an SSH agent issue (no running ssh-agent, missing key, passphrase prompt) — not a remote configuration problem. If you can't push from this session, leave the commit locally and tell the user to push manually from their terminal where SSH auth works.

### CI: no `just` dependency on GitHub runners

GitHub Actions runners do **not** have `just` installed. Any CI job that calls `just <target>` will fail. Replace with inline bash commands that replicate the Justfile target logic. The `Justfile` is a local convenience only — CI must be self-contained.

### CI: pre-built binaries, not crates.io installs

Tools like `cargo-insta`, `cargo-audit`, etc. should install from pre-built GitHub release binaries, never via `cargo install`. Compiling Rust tools from source on every runner wastes 30-60s and can fail on memory-constrained runners. Use the pattern:
```bash
# Get latest version tag
VERSION=$(curl -s https://api.github.com/repos/<owner>/<repo>/releases/latest | grep '"tag_name"' | sed -E 's/.*"v([^"]+)".*/\1/')
# Download and extract pre-built binary
curl -L "https://github.com/<owner>/<repo>/releases/download/v${VERSION}/<binary>-x86_64-unknown-linux-musl.tar.gz" | tar xz -C ~/.cargo/bin
```
