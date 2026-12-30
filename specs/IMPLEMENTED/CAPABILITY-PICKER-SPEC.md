# Capability Picker — On-Demand Activation of Skills & Tools

Status: **Implemented (2026-12-23) — archived.** Delivered across nine commits: crate core (`061393a`), CLI (`5313d3c`), MCP exposure (`de3851e`), policy layer (`3b56b66`), recursive scan fix (`d8d1c38`), trim batches (`2cf2cae`, `a875e58`), escalation wiring + persisted core (`f09b6b3`), curated rule-set config (`6ed756c`). All six §10 questions carry final decision records (Q5/Q6 user-confirmed); §11 success criteria demonstrated end-to-end (pick→apply→toggle→session-isolation demo). Sole deferred item: optional data-driven core seeding — measured "not yet" (zero repo-catalog skills ≥10% cross-session universality; reusable measurement procedure preserved in §10 Q2). Successor spec: `specs/ACTIVE/SKILL-TELEMETRY-FLYWHEEL-SPEC.md` — the usage-capture + analysis loop that makes seeding and curation data-driven over time.
Scope: New `crabjar-capability-picker` crate (workspace member) providing an activation/selection layer over the existing tool registry + skill loader; CLI + MCP exposure. Additive — does not change registry/skills behavior.
Prerequisites: `crabjar-tool-registry` (catalog, Layer 2 authority), `crabjar-skills` (loader/manifest), `crabjar-tool-binding` (skill→registry bridge) all present and working. JEV decision layer (`crabjar-conductor/src/decision/`) available as an optional selection backend.

## §0 Problem Statement

Crabjar's skill/tool ecosystem is **force-loaded**: `SkillLoader::discover()` loads every skill, `ToolBinder::bind_all()` registers every tool, and everything registered is treated as *available*. There is no notion of "what is **on** for this task."

This creates two problems:

1. **Context bloat.** Because everything is always available, agent harnesses (Hermes, crabjar-agent) tend to load all skill/tool metadata into context. `crabjar-development`'s SKILL.md hit the 100K char ceiling and had to be trimmed by eviction — a symptom of skills being context-budget artifacts rather than on-demand references.

2. **No selection brain.** There is no layer that answers "given task X, which capabilities should be active?" Selection today is implicit (all-or-nothing) or absent.

The fix is an **activation layer** that separates *catalog* (what exists — already built) from *activation* (what's on — missing). Once capabilities are toggled on demand by a picker, force-loading becomes unnecessary and trimming skills/tools becomes safe.

**Key insight:** `registration ≠ activation`. The registry answers "does this tool exist?"; the picker answers "should it be on right now?"

## §1 Design Principles

1. **Catalog vs activation are separate concerns.** The registry/skills crates are the stable catalog (inside the glass). The picker is a policy/selection layer (outside the glass) that reads the catalog as data and never mutates it. A good abstraction: the outside can come and go through the picker; the catalog doesn't flinch.

2. **Extend, don't rebuild.** The picker consumes `ToolRegistry` + `SkillLoader` output. It does not re-implement discovery, registration, or skill parsing.

3. **Pluggable decision model.** Selection is a strategy behind a trait. Default = deterministic trigger/tag matching (Hermes-proven, no LLM). Optional backend = JEV decision layer for nuanced/ambiguous cases. Mirrors crabjar's hybrid attention pattern (ADR-009: fast rules filter, escalate to semantic evaluation).

4. **Session/task-scoped activation.** Activation state is keyed by session (or task/run id), so different tasks get different capability sets without polluting a global toggle.

5. **Explicit over implicit.** Toggles are first-class API calls (`activate`/`deactivate`), not magic. The picker *proposes*; the agent or policy can *override*.

6. **Additive and reversible.** Existing registry/skills/binding behavior is unchanged. Removing the picker crate leaves everything working (just force-loaded again).

## §2 Architecture

```
┌──────────────────────────────────────────────────────────────┐
│                        Agent / Harness                       │
│              (Hermes via MCP · crabjar-agent · CLI)          │
└───────────────┬──────────────────────────────────┬───────────┘
                │ capability_select(task)      │ capability_activate(name)
                ▼                              ▼
┌──────────────────────────────────────────────────────────────┐
│                  crabjar-capability-picker                   │
│  ┌────────────┐  ┌──────────────┐  ┌──────────────────────┐  │
│  │  Picker    │  │  Activation  │  │  SelectionStrategy   │  │
│  │ (select)   │──▶  Store       ◀──│  - TriggerMatcher    │  │
│  └─────┬──────┘  │ (session-    │  │  - JevBackend (opt)  │  │
│        │         │ scoped state)│  └──────────────────────┘  │
│        ▼         └──────────────┘                            │
│  ┌────────────────────┐                                      │
│  │  Capability model  │ (unifies skill + tool surfaces)      │
│  └─────────┬──────────┘                                      │
└────────────┼─────────────────────────────────────────────────┘
             │ reads as data (never mutates)
             ▼
┌────────────────────┐   ┌────────────────┐   ┌──────────────────┐
│ crabjar-tool-      │   │ crabjar-skills │   │ JEV decision     │
│ registry (catalog) │   │ (loader/       │   │ layer (optional) │
│  [Layer 2, stable] │   │     manifest)  │   │                  │
└────────────────────┘   └────────────────┘   └──────────────────┘
        ▲ inside the glass (stable substrate) ▲   outside (policy/evolving)
```

The picker sits **above** the registry/skills layer and depends on them; they never depend on it. Exact layer number to be confirmed against `crabjar-architecture`'s 8-layer model during implementation (the picker is policy-on-authority, so likely Layer 3+).

## §3 Capability Model

A **Capability** is the unified, toggleable unit — either a skill surface or a standalone tool:

```rust
pub enum CapabilityKind { Skill, Tool }

pub struct Capability {
    pub id: String,              // stable identifier (skill name or tool name)
    pub name: String,
    pub kind: CapabilityKind,
    pub description: String,
    pub triggers: Vec<String>,   // from skill manifest triggers / tool metadata
    pub tags: Vec<String>,       // from manifest tags / registry metadata
    pub origin: String,          // originating skill name or "registry"
    pub execution_policy: String,// low_risk | medium_risk | high_risk
    pub trust_layer: u32,
}
```

Capabilities are **projected** from existing sources (not stored separately):
- From `crabjar-skills`: each `LoadedSkill` → one Skill capability (id = manifest name; triggers/tags from manifest).
- From `crabjar-tool-registry`: each `ToolRow` not already covered by a skill → one Tool capability.

Projection keeps the catalog authoritative — the picker holds no independent copy of tool/skill definitions.

## §4 Activation Layer

The activation store tracks what is **on**, scoped per session. New SQLite table (in the picker's own DB, or an added table in the registry DB — see Open Questions):

```sql
CREATE TABLE capability_activations (
    session_id    TEXT NOT NULL,
    capability_id TEXT NOT NULL,
    active        INTEGER NOT NULL,          -- 0/1
    source        TEXT NOT NULL,             -- "picker" | "manual" | "default"
    activated_at  TEXT NOT NULL,             -- RFC3339
    PRIMARY KEY (session_id, capability_id)
);
```

- **Default policy (proposed):** capabilities are *available but inactive* until the picker or an explicit toggle activates them. A small always-on core (e.g., guard, exec, memory) may be seeded `active=1, source="default"` per session. This inversion is what makes trimming safe.
- Activation state is **session-scoped**, so concurrent tasks don't interfere. A global default set can be overlaid if needed.

## §5 Picker & Decision Model

```rust
pub struct TaskContext {
    pub description: String,
    pub tags: Vec<String>,
    pub session_id: String,
    // optional: repo_state, prior selections, budget hints
}

pub struct Selection {
    pub activate: Vec<String>,     // capability ids to turn on
    pub deactivate: Vec<String>,   // capability ids to turn off
    pub rationale: String,         // why (for telemetry/audit)
    pub confidence: f64,
}

pub trait SelectionStrategy: Send + Sync {
    fn select(&self, ctx: &TaskContext, catalog: &[Capability]) -> Result<Selection>;
}
```

Two strategies ship:

1. **`TriggerMatcher` (default).** Scores each capability by matching `ctx.description`/`ctx.tags` against capability `triggers` + `tags` (substring/token overlap, Hermes-style). Deterministic, fast, no LLM. Returns ranked selection with confidence = match score.

2. **`JevBackend` (optional — the "dev decision model").** Delegates to crabjar's JEV decision layer (`crabjar-conductor/src/decision/`) for nuanced selection when trigger matching is ambiguous or policy requires semantic judgment. Uses the existing structural fast-path + embedding fallback.

The `Picker` **composes** strategies: run `TriggerMatcher` first (fast path); if confidence < threshold or the strategy chain includes JEV, escalate to `JevBackend`. This mirrors ADR-009's hybrid attention layer (cheap filter → semantic escalation).

## §6 Toggle API

Explicit on-demand control, callable by the agent or policy:

```rust
impl Picker {
    pub fn select(&self, ctx: &TaskContext) -> Result<Selection>;       // propose
    pub fn activate(&self, session: &str, cap_id: &str) -> Result<()>;  // force on
    pub fn deactivate(&self, session: &str, cap_id: &str) -> Result<()>;// force off
    pub fn list_active(&self, session: &str) -> Result<Vec<Capability>>;
    pub fn apply(&self, session: &str, sel: &Selection) -> Result<()>;  // commit a Selection
}
```

`select` proposes; `apply` commits (writes activation state). Separating propose/commit lets the agent inspect and override before anything changes.

## §7 Exposure

- **CLI** (`crabjar capability ...`) — shipped surface:
  - `capability list [--kind skill|tool] [--session <id>]` — catalog projection with activation state
  - `capability pick --task "..." [--session <id>] [--threshold f] [--dry-run] [--no-escalate]` — select + commit (matcher-first; weak matches escalate through the in-process rules brain)
  - `capability core list|add <id>|remove <id>` — manage the always-on core set (§10.2; persists to the activation DB, takes effect for subsequent invocations)
  - `capability activate|deactivate <id> [--session <id>]` — explicit toggle (core members are immune)
  - `capability active [--session <id>]` — what's on (includes core)
- **MCP server** (`crabjar-mcp-tool-registry`, shares the activation DB with the CLI): tools `capability_search`, `capability_select` (both take `escalate: bool?`, default true), `capability_activate`, `capability_list_active`, `capability_list`. This lets Hermes/agents query "what should be on for this task?" and toggle — the crabjar equivalent of Hermes' own deferred catalog (tool_search → tool_describe → tool_call).

## §8 How This Enables Trimming

Once the picker + activation layer exist:
- Skills/tools are **registered** (catalog) but **not force-loaded**.
- The picker activates only what's relevant per task; the agent fetches details on demand.
- Always-on context shrinks to invariants (guard, exec, memory); everything else is retrieved when relevant.
- Trimming SKILL.md / tool surfaces becomes safe because nothing depends on force-loading — the deferred cleanup is unblocked by this work.

## §9 First Slice (MVP)

Build order, each independently testable:

1. **`crabjar-capability-picker` crate** (new workspace member):
   - `capability.rs` — Capability model + projection from skills/registry
   - `activation.rs` — session-scoped activation store (SQLite)
   - `strategy.rs` — `SelectionStrategy` trait + `TriggerMatcher` default
   - `picker.rs` — Picker (select/apply/activate/deactivate/list_active)
2. **Wire to existing crates** — project from `ToolRegistry` + `SkillLoader` (no catalog duplication).
3. **CLI subcommand** — `crabjar capability list|active|select|activate|deactivate`.
4. **Tests** — projection, activation persistence, trigger-matching selection, toggle round-trip.

**Phase 2:** MCP server exposure — **done** (`de3851e`; 5 tools in `crabjar-mcp-tool-registry`, shares the activation DB with the CLI). Policy layer — **done**: `DecisionClient` transport-agnostic port + `JevBackend` strategy (catalog-validates model output) + matcher-first `CompositeStrategy` (escalates below confidence threshold; dead-brain fallback keeps matcher result) + always-on-core mechanism (`Picker::with_core`; core immune to explicit and model-driven deactivation). §10.3 **decided (b)**: in-process deterministic rules brain — `InProcessRules` (`DecisionClient` impl: best-effort top-k overlap ranking + optional `DomainRule` boosts; no network, no new deps), implemented in the picker crate rather than conductor's async `JevEvaluator` (goal-lifecycle-scoped; substrate→app dependency would invert). Option (a) chat-endpoint adapter = known upgrade path for heavy runs, deliberately deferred. **Follow-ups shipped (`f09b6b3`):** escalation wired into CLI (`pick --no-escalate` opt-out) and MCP (`search`/`select` param `escalate`, default true) through `default_strategy(threshold, escalate)` — a single-owner helper in the picker crate so both surfaces construct identical behavior; core policy persisted (`core_capabilities` table in the activation DB, `capability core list|add|remove`, store/picker passthroughs with catalog validation on add); §10.2 seeding criterion measured from telemetry (see Q2 decision record). **Rule curation shipped (commit pending):** `capability_picker/rules.conf` — pipe-delimited config (`name | keywords | match-tokens | boost`) parsed by dep-free `parse_rules`/`load_rules` in the picker crate (missing file = empty set; malformed errors with line numbers); 9 curated domain rules seeded from the repo catalog + telemetry (github-pr, ci-cd, rust-dev, code-audit, research, docs-process, gpu-kernel, session-memory, system-arch). `default_strategy` takes the caller's rule set — CLI and MCP load the same file. Verified: 50+1 picker tests (incl. seed-file parse guard), 7/7 MCP, clippy clean, module gate PASS; CLI smoke shows a weak-overlap task escalating with `rules fired: github-pr`, lifting the GitHub cluster to 4-of-5 top slots while negative controls stay honest. Remaining: optional data-driven core seeding.

## §10 Open Questions

1. **Placement:** new crate `crabjar-capability-picker` (proposed — clean glass boundary, avoids bloating the already-591-line `tool_registry.rs`, keeps catalog stable while picker evolves) vs extending `tool_registry`?
2. **Default activation:** opt-in-only (everything off until picker/toggle) vs small always-on core + opt-in rest (proposed)? Which capabilities seed the core? — **MECHANISM SHIPPED + SEEDING DECIDED 2026-12-23:** core persists in the activation DB (`core_capabilities` table), managed via `capability core list|add|remove`, loaded into every picker construction, immune to explicit and model-driven deactivation. Seeding criterion: **cross-session universality ≥10%** of skill-using sessions (state.db telemetry; 216 sessions, ~6.5-month window). Measured: **zero repo-catalog skills meet the bar** — the two that do (shor-grover-quantum-gym 16.7%, crabjar-development 10.2%) are hermes-global, outside this catalog's projection. Decision: core stays **empty by default**; seeding is a data-driven act (`capability core add`) when usage warrants — not a hardcoded library opinion. Re-measure at each skill-ecosystem audit. Measurement procedure (reusable): cross-session universality = distinct skill-using sessions per skill ÷ total skill-using sessions, from `~/.hermes/state.db` messages tables (`skill_view` mentions; 216 sessions over the ~6.5-month window at time of writing). Seed only above 10%.
3. **Decision model:** TriggerMatcher default + JEV escalation (proposed) vs JEV-only vs matching-only? Is "dev decision model" specifically asking for JEV as the primary brain? — **DECIDED 2026-12-23 (b):** in-process rules brain for now, implemented as `InProcessRules` in the picker crate (deterministic top-k + `DomainRule` boosts) rather than conductor's `JevEvaluator` (async/endpoint-oriented; substrate→app dependency would invert). Option (a) chat endpoint = known upgrade path for heavy runs — deferred by user direction, not abandoned. Option (c) kev-9b criteria work: not pursued.
4. **Activation storage:** picker's own SQLite DB vs an added table in the registry DB? (Own DB keeps the catalog untouched; shared DB simplifies queries.) — **DECIDED BY SHIPPING 2026-12-23:** own DB at `capability_picker/activations.db` (`*.db` gitignored). Rationale: catalog untouched (glass boundary); picker removable without touching registry state. Shared-DB query convenience not needed at this scale.
5. **Naming:** "capability" collides semantically with conductor's *capability-based access control* (permissions). Keep `capability` (defined here as "toggleable tool/skill surface") or rename to avoid confusion (e.g., `toolset`, `activation-picker`)? — **CONFIRMED 2026-12-23 (user):** keep `capability`. §3 defines it precisely; conductor's access-control sense lives in a different subsystem and both are crabjar-internal. Rename cost (CLI/MCP/docs churn) outweighs collision risk.
6. **Consumer priority:** Hermes-via-MCP first, or crabjar-agent runtime first? (Both served by CLI+MCP; affects phase-2 ordering.) — **CONFIRMED 2026-12-23 (user):** Hermes-via-MCP first — it shipped first (`de3851e`) because Hermes is the primary consumer of deferred catalogs. crabjar-agent runtime integration (picker.apply → exec-pipeline telemetry) is the follow-on when that wiring lands.

## §11 Success Criteria

- An agent can query "what capabilities should be active for task X?" and get a ranked `Selection` with rationale.
- Explicit `activate`/`deactivate` toggles work and persist per session.
- Trigger-matching selection works **without an LLM**; JEV backend is pluggable behind the same trait.
- CLI + MCP expose the full API.
- Existing registry/skills/binding behavior is unchanged (purely additive).
- A demo shows: with the picker on, a task activates only relevant capabilities; force-loading is no longer required.