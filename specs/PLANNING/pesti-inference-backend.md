# Pesti Inference Backend: `BackendKind::Pesti`

**Status:** Proposed  
**Date:** December 10, 2026  
**Author:** Agent (scoped from user direction)  
**Related:** `specs/spec.md` §4 I1 / C1, `ORCHESTRATOR-MCP-INTEGRATION-SPEC.md`

## Problem Statement

The orchestrator's inference backend seam supports exactly one backend. `BackendKind`
(`crates/orchestrator/src/backend/mod.rs`) has a single variant, `UnslothStudio`, so every agent
session pins to Unsloth regardless of available hardware or workload needs. The backend-swap goal —
CUDA via pesti vs CPU/Vulkan via llama-server/Unsloth, chosen per placement decision — is
unreachable until a second backend exists.

## Verified Current State (2026-12-10)

- `crates/orchestrator/src/backend/mod.rs` defines the `InferenceBackend` trait (generate,
  extract_text, extract_tool_calls, session lifecycle) and `BackendKind { UnslothStudio }`. The seam
  is designed; only one implementation exists.
- `pesti-server` (pesti repo) already exposes an OpenAI-compatible HTTP API:
  `/v1/chat/completions` (with SSE streaming), `/v1/models`, `/v1/models/load|unload`, `/health`.
  Same surface class as Unsloth Studio / LM Studio.
- The existing pesti integration in crabjar-conductor (`examples/jev_pesti_integration.rs`) is a
  structural-tokenizer → JEV risk-decision axis, not inference. No overlap; no reuse expected beyond
  crate familiarity.

## Approach (high level)

1. Add `BackendKind::Pesti`.
2. Adapter: if the existing Unsloth client is generic OpenAI-compatible HTTP, this is mostly an
   endpoint/config variant; if specialized, a thin adapter implementing `InferenceBackend` against
   pesti-server's routes. Verify which before building — the backlog note assumed config-variant.
3. Map model load/unload to `/v1/models/load|unload` so placement decisions can actually move models
   between nodes.
4. Define failure semantics: unreachable pesti-server → typed error; decide fallback-to-Unsloth vs
   hard-fail per session policy.

## Acceptance Criteria

- An agent session can be routed to a pesti-server endpoint and complete a chat completion
  end-to-end.
- Backend selection can see pesti-served models (via `/v1/models`) alongside Unsloth models.
- Failure behavior is defined, implemented, and tested (unreachable backend, model-not-loaded).

## Non-Goals

- Fleet placement policy (which node/backend per workload) — that's I4/C2, downstream of this seam
  existing.
- Compression-mode selection (lossless-uniform vs metric-aware-delta) — research lane; see
  `pesti/specs/LEARNED-RETENTION-FROM-DECAY.md`.
- Streaming/tool-call parity beyond what the `InferenceBackend` trait already requires.

## Open Questions

- Does pesti-server's `/v1/chat/completions` support tool calls / structured output that
  `extract_tool_calls` needs, or does that path stay Unsloth-only initially?
- Which nodes run pesti-server today (ftw3 GPU expected; artix-box/lappy/sovnode?) — deployment note
  belongs in the mirror-lab manifest eventually.
- Auth/CORS posture for pesti-server over tailscale (compare: jambo API server pattern).