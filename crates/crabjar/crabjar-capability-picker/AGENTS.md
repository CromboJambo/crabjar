# AGENTS.md — crabjar-capability-picker

> Purpose: On-demand activation/selection layer for skills and tools. Separates the *catalog* (what exists) from *activation* (what is ON for a given task/session), so agents toggle capabilities on demand instead of force-loading everything.

## Layer

Policy/selection layer sitting **above** `crabjar-tool-registry` (Layer 2 authority, the catalog). Depends on the registry; the registry never depends on this crate. Exact layer number to confirm against `crabjar-architecture`'s 8-layer model (policy-on-authority → likely Layer 3+).

## Public API

- **Capability model** (`capability.rs`) — `Capability` unifies a skill surface or tool surface into one toggleable unit; `TaskContext`, `Selection`, tokenization helpers.
- **Sources** (`source.rs`) — project skills from `.agents/skills/*/SKILL.md` frontmatter and tools from the registry catalog into `Vec<Capability>`. Dependency-free focused frontmatter parser (no serde_yaml).
- **Activation store** (`activation.rs`) — session-scoped SQLite table tracking which capabilities are active, with source attribution (picker/manual/default).
- **Strategy** (`strategy.rs`) — `SelectionStrategy` trait + `TriggerMatcher` default (deterministic token-overlap on name/description/triggers/tags; no LLM). Seam for a future JEV escalation backend.
- **Picker** (`picker.rs`) — orchestrates `select` (propose) / `apply` (commit) / `activate` / `deactivate` / `list_active`.

## Key Files

- `src/lib.rs` — crate entry + re-exports
- `src/capability.rs` — Capability model, TaskContext, Selection, tokenize
- `src/source.rs` — skill (SKILL.md) + tool (registry) projections, frontmatter parser
- `src/activation.rs` — session-scoped activation store (SQLite)
- `src/strategy.rs` — SelectionStrategy trait + TriggerMatcher
- `src/picker.rs` — Picker orchestration

## Dependencies

crabjar-tool-registry, rusqlite, serde, serde_json, thiserror, tracing, chrono. Dev: tempfile.

## Pitfalls

- **The real skill ecosystem is SKILL.md, not manifest.json.** `.agents/skills/` contains 60 Hermes-format `SKILL.md` files and ZERO `manifest.json`. `crabjar-skills`' loader scans for `manifest.json` and therefore sees none of them. This crate reads SKILL.md frontmatter directly. If crabjar-skills later gains SKILL.md support, prefer projecting through it.
- **Matching signal is name + description.** Current skills carry no `triggers:` (0/60) and almost no tags; the description field ("use this skill when… trigger when…") is the primary signal. TriggerMatcher scores token overlap on name+description(+triggers/tags when present). Don't assume triggers exist.
- **registration ≠ activation.** The catalog answers "does this exist"; this crate answers "should it be on now." Keep them separate — never mutate the registry from here.
- **Session-scoped state.** Activation is keyed by session_id; concurrent tasks don't interfere. Default policy is available-but-inactive (opt-in), which is what makes trimming skills safe.
- **JEV escalation is a phase-2 seam.** MVP ships TriggerMatcher only. The `SelectionStrategy` trait is the seam: a future `JevBackend` + composite strategy (matcher fast-path → JEV escalation below threshold) plugs in without changing Picker. See spec §5 / ADR-009 hybrid-attention pattern.