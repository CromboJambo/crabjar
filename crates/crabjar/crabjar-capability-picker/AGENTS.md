# AGENTS.md — crabjar-capability-picker

> Purpose: On-demand activation/selection layer for skills and tools. Separates the *catalog* (what exists) from *activation* (what is ON for a given task/session), so agents toggle capabilities on demand instead of force-loading everything.

## Layer

Policy/selection layer sitting **above** `crabjar-tool-registry` (Layer 2 authority, the catalog). Depends on the registry; the registry never depends on this crate. Exact layer number to confirm against `crabjar-architecture`'s 8-layer model (policy-on-authority → likely Layer 3+).

## Public API

- **Capability model** (`capability.rs`) — `Capability` unifies a skill surface or tool surface into one toggleable unit; `TaskContext`, `Selection`, tokenization helpers.
- **Sources** (`source.rs`) — project skills from `.agents/skills/*/SKILL.md` frontmatter and tools from the registry catalog into `Vec<Capability>`. Dependency-free focused frontmatter parser (no serde_yaml).
- **Activation store** (`activation.rs`) — session-scoped SQLite table tracking which capabilities are active, with source attribution (picker/manual/default), plus the `core_capabilities` table for the always-on core set (§10.2).
- **Strategy** (`strategy.rs`) — `SelectionStrategy` trait + `TriggerMatcher` default (deterministic token-overlap on name/description/triggers/tags; no LLM).
- **Decision layer** (`decision.rs`) — `DecisionClient` transport-agnostic port + `JevBackend` strategy adapter + `CompositeStrategy` (matcher-first, escalates weak matches below threshold) + `default_strategy(threshold, escalate, rules)` — the single owner of escalation wiring so CLI and MCP construct identical behavior.
- **Rules brain** (`rules.rs`) — `InProcessRules` (deterministic `DecisionClient`: overlap ranking + `DomainRule` boosts, no network) + `parse_rules`/`load_rules` for the pipe-delimited rule-set config (policy as data; missing file = empty set, malformed errors with line numbers).
- **Picker** (`picker.rs`) — orchestrates `select` (propose) / `apply` (commit) / `activate` / `deactivate` / `list_active`; always-on core (`with_core`, immune to deactivation) persists in the activation DB.

## Key Files

- `src/lib.rs` — crate entry + re-exports
- `src/capability.rs` — Capability model, TaskContext, Selection, tokenize
- `src/source.rs` — skill (SKILL.md) + tool (registry) projections, frontmatter parser
- `src/activation.rs` — session-scoped activation store (SQLite)
- `src/strategy.rs` — SelectionStrategy trait + TriggerMatcher
- `src/decision.rs` — DecisionClient port, JevBackend, CompositeStrategy, default_strategy
- `src/rules.rs` — InProcessRules brain, DomainRule, rule-set config parser
- `src/picker.rs` — Picker orchestration
- `src/usage.rs` — UsageSink port, SqliteUsageSink, usage_events schema
- `src/stats.rs` — compute_stats analysis (counts, rule effectiveness, zero-usage)

## Dependencies

crabjar-tool-registry, rusqlite, serde, serde_json, thiserror, tracing, chrono. Dev: tempfile.

## Pitfalls

- **The real skill ecosystem is SKILL.md, not manifest.json.** `.agents/skills/` contains 60 Hermes-format `SKILL.md` files and ZERO `manifest.json`. `crabjar-skills`' loader scans for `manifest.json` and therefore sees none of them. This crate reads SKILL.md frontmatter directly. If crabjar-skills later gains SKILL.md support, prefer projecting through it.
- **Matching signal is name + description.** Current skills carry no `triggers:` (0/60) and almost no tags; the description field ("use this skill when… trigger when…") is the primary signal. TriggerMatcher scores token overlap on name+description(+triggers/tags when present). Don't assume triggers exist.
- **registration ≠ activation.** The catalog answers "does this exist"; this crate answers "should it be on now." Keep them separate — never mutate the registry from here.
- **Session-scoped state.** Activation is keyed by session_id; concurrent tasks don't interfere. Default policy is available-but-inactive (opt-in), which is what makes trimming skills safe.
- **Escalation is shipped, not a seam.** Matcher-first composition is live: `CompositeStrategy` routes weak matches (< 0.5 confidence) through `JevBackend(InProcessRules)`. The brain reads its curated rule set from `capability_picker/rules.conf` at repo root (pipe-delimited; see `parse_rules` docs) — CLI and MCP load the same file via `default_strategy`. Curate rules at ecosystem audits; the `seed_rules_conf_parses` test guards the shipped file. A remote decision backend (chat endpoint, spec §10.3 option (a)) swaps in behind `DecisionClient` without touching callers.