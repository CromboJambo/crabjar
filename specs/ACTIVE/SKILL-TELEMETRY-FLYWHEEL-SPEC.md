# Skill Telemetry Flywheel — Usage Capture → Analysis → Curation Loop

Status: MVP implemented (2026-12-24, commit `076bda0`) — capture + stats live on CLI and MCP; phases 2–3 pending.
Scope: New capture + analysis layer over the capability picker and MCP surface; `crabjar capability stats` CLI; usage-event storage. Additive — no change to picker selection behavior or the registry catalog.
Prerequisites: `crabjar-capability-picker` (complete — archived spec in `specs/IMPLemented/CAPABILITY-PICKER-SPEC.md`), MCP capability tools (`de3851e`), `crates/telemetry` substrate (flight.db schema, DAGR span pipeline) available for phase 3.

## §0 Problem

The flywheel is crabjar's north star (AGENTS.md): great Rust tools → agents use them → telemetry captures how → that data trains better agents → repeat. The capability picker completed the "agents use them" half — capabilities can now be selected and toggled on demand via CLI + MCP, with curated rules deciding weak matches.

The "telemetry captures how" half is missing. Usage signal exists but is scattered and unqueried:

- **Hermes `state.db` skill_view history** — external source; the §10.2 universality measurement was a one-off ad-hoc SQL session, not a repeatable command.
- **`Selection.rationale` strings** — documented "for telemetry/audit", zero consumers today. Rule-firing evidence ("rules fired: github-pr") evaporates with the response.
- **Activation rows** — state, not events. No history of what was *proposed* vs *applied* vs *actually used*; deactivations leave no trace of why.
- **MCP tool calls** — unlogged entirely.

Consequence: every curation act (core seeding, rule tuning, trim batches) requires manual forensics. Trim batches 1–4 and the §10.2 empty-core decision each worked, but each was a bespoke analysis session with its own queries. The flywheel only spins if capture is continuous and analysis is one command.

## §1 Design Principles

1. **Capture as data, never as coupling.** Usage events emit through a small sink port (glass seam — same pattern as `DecisionClient`); the storage concrete is swappable. The picker never names a schema beyond its own store.
2. **Local-first, inspectable, portable** (AGENTS.md Data Ownership — an architectural constraint, not a policy page): events live in local SQLite; the schema is documented and stable; export is a file copy or SQL dump; nothing phones home; no opt-out needed because there is nothing to opt out of.
3. **Deterministic analysis.** Stats are SQL + token math — no LLM in the measurement path (same philosophy as the rules brain: cheap deterministic first, escalate only where judgment is genuinely required).
4. **Every curation act traceable to evidence.** `core add`, `rules.conf` edits, and archive batches should cite a stats output. The loop closes by making the evidence cheap to produce, not by automating the judgment.
5. **Additive and reversible.** Picker behavior is unchanged when capture is off; event tables are droppable without affecting selection.

## §2 Architecture

```
picker.select/apply/activate/deactivate ──┐
MCP capability_search/select/...          ├──▶ UsageSink (port) ──▶ usage_events (SQLite)
exec-pipeline outcomes (phase 3)        ──┘                               │
                                                                          ▼
                                          `crabjar capability stats` (analysis)
                                                                          │
                                                          ┌───────────────┼───────────────┐
                                                          ▼               ▼               ▼
                                                   core seeding     rule curation    trim batches
                                                   (core add)       (rules.conf)     (.archive/)
                                                          └───────────────┴───────────────┘
                                                                   re-measure ↺
```

Capture sits at the picker's operation boundaries (one choke point per surface); MCP shares the picker's store, so both surfaces are captured by the same emit path. Phase 3 adds the exec pipeline as a third source correlating selections with command outcomes.

## §3 Event Model

```rust
pub enum EventType { Proposed, Applied, Activated, Deactivated, McpCall }
pub enum Source { Cli, Mcp, Runtime }

pub struct UsageEvent {
    pub timestamp: String,           // RFC3339
    pub session_id: String,
    pub event_type: EventType,
    pub source: Source,
    pub capability_ids: Vec<String>, // batch row: one event per operation, ids inline
    pub task_digest: Option<String>, // first 120 chars of the task description
    pub rationale: Option<String>,   // selection rationale verbatim (rule-fire audit)
}
```

- **Batch rows** (one row per operation, ids inline) over per-capability fan-out: operations are atomic; per-capability views are a query-time concern.
- **`task_digest` truncated**: enough to cluster tasks by domain without retaining full prompts — minimal retention serves data ownership.
- **`rationale` verbatim**: fired-rule names make rule-effectiveness analysis possible without re-running selections.

Storage proposal (open question Q1): a `usage_events` table in the picker's own activations DB — zero new deps, one DB for all picker state, export = file copy. Alternative: flight.db via `crates/telemetry` (substrate branding, DAGR integration) — a phase-3 concern when exec-pipeline wiring lands; the sink port makes migration reversible.

## §4 Analysis Surface

`crabjar capability stats [--since <days>] [--session <id>]`:

- **Per-capability counts**: proposed / applied / activated / deactivated, last-used timestamp.
- **Rule effectiveness**: per-rule fire count and how often fires correlated with *applied* selections — rules that fire but never correlate are curation candidates (the cuda-oxide/"review" bleed observed during rule curation is exactly this class).
- **Universality report**: the §10.2 Q2 procedure, run against local events once capture has accumulated its own window. Hermes `state.db` remains a supplementary read-only source until then (coupling flagged in Q4).
- **Zero-usage candidates**: capabilities with no events in the window → trim-batch input (the batches 1–4 pattern: archive, never delete; manifest + reversible).

## §5 The Act Loop (proven primitives, now evidence-fed)

| Act | Primitive | Evidence input |
|---|---|---|
| Core seeding | `capability core add <id>` | universality ≥ threshold (currently 10%) |
| Rule curation | `rules.conf` edit | fired-vs-applied correlation |
| Trimming | `.archive/` batch + manifest | zero-usage window |

Each act records its evidence source in the commit message; the next audit re-measures. The loop is deliberately human-in-the-loop on judgment — automation is for producing evidence cheaply, not for making the call.

## §6 First Slice (MVP) — implemented 2026-12-24 (`076bda0`)

1. `usage_events` table + emit methods (sink port shape per Q1). ✅
2. Emit on picker `select` / `apply` / `activate` / `deactivate` — CLI path first; MCP shares the store, so both surfaces are captured by the same code. ✅
3. `crabjar capability stats` command: per-capability counts + rule effectiveness + zero-usage list. ✅
4. Tests: emit round-trip, stats aggregation, rationale preservation, digest truncation. ✅ (64 crate tests; loop demo verified all four event types, correlated and uncorrelated rule fires)

**Phase 2:** MCP call logging with caller identity; task-domain clustering for curation reports.
**Phase 3:** exec-pipeline integration — correlate `picker.apply` with command outcomes (`request → guard → concierge → telemetry → outcome`); DAGR span emission for terrarium visualization (the `crates/telemetry` `dagr_span_processor` pattern: OTel spans as source of truth, DAGR as transport, renderers disposable).

## §7 Data Ownership Compliance

- Local SQLite only; no network egress in capture or analysis paths.
- Schema documented here and in the picker crate's AGENTS.md; stable across versions (additive migrations only).
- Export: `sqlite3 activations.db .dump` or file copy; import symmetric.
- Retention: events accumulate locally; pruning is user-driven (`stats --prune-before`), never automatic deletion without a manifest.

## §8 Open Questions

1. **Storage:** picker's own activations DB (proposed — zero deps, one policy DB) vs flight.db via `crates/telemetry` (substrate branding, DAGR-ready)? The sink port makes this reversible; phase 3 may migrate.
2. **Granularity:** batch rows (proposed) vs per-capability fan-out? Query-time views handle the difference either way.
3. **Retention/pruning:** age-based prune command (proposed) vs session-count cap vs no pruning at all (events are small; disk is cheap)? No auto-prune regardless.
4. **Hermes `state.db` as supplementary source:** read-only best-effort for universality until crabjar-native capture accumulates its own window? Couples the CLI to an external schema — proposal: keep that query as a documented procedure (picker spec §10 Q2), not code.
5. **DAGR emission in v1?** Terrarium visualization is nice-to-have; propose phase 3 alongside exec-pipeline wiring, not MVP.

## §9 Success Criteria

- Every picker operation (CLI + MCP) produces an inspectable event row without changing selection behavior.
- `crabjar capability stats` answers: what was proposed/applied/activated this week, which rules actually helped, what has zero usage.
- A curation act (seed / rule edit / archive batch) can cite a stats output as evidence in one step.
- Data-ownership constraints hold: local-only, documented schema, exportable, prunable.
- Demo: run N sessions with the picker → stats report → one evidence-cited curation act → re-measure shows the change.