# Lab Connections Spec — First-Pass Exploration Notes

**Status:** Draft (exploration notes, not a change proposal)
**Date:** 2026-12-10
**Author:** new model, first session in the lab
**Scope:** observations + ideas only. No code, config, or docs were modified to produce this file.

---

## 1. Orientation Map

What I found after a breadth-first sweep of `~/projects` (active repos, specs, git logs):

| Repo | Role (as practiced, not as documented) | Current state evidence |
|------|----------------------------------------|------------------------|
| **crabjar** | Hub: agent tooling layer (guard, memory+waypoints, orchestrator, MCP) | Orchestrator MCP stages 1–3 landed today: `1f76d62` (session persistence), `9b839e4` (dynamic tool discovery), `daa6f8b` (stage 3 dispatch priority + schema-aware args). Waypoints shipped v0.14.0. Conductor deployed on jambo:8091. |
| **pesti** | Inference substrate ("portable execution") | Active specs: continuous batching, KV-cache compression, gated-deltanet, causal-correctness testing. `pesti-server` (axum) exposes `/v1/models`, `/v1/chat/completions`, `/v1/models/load|unload`, `/health`. `pesti-mcp-server` exposes structural tokenizer + crabjar-sandbox proxy tools. |
| **riod** | Per-node resource supervisor; fleet routing ambitions | Phase 3.6 (fleet coordination via crabjar-conductor) and 3.7 (unkernel WASM isolation, WIP) committed. `specs/WAYPOINT_ROUTING_SPEC.md` (Phase 4.1) drafted, explicitly integrates crabjar waypoints + conductor. Design principle: "rIOd routes, crabjar stores." |
| **home-lab** | IaC + fleet monitoring design docs + model inventory | `models-registry.toml` (121 entries, scanned 2026-12-08) + `model-scanner` CLI added Dec 7 (`a0c1829`) — SSHes fleet via `topology.toml`, discovers `.gguf`/`.safetensors`/`.bin`, flags duplicates/stale/broken. |
| **mirror-lab** | Append-only audit/event log infra | Has a `crabjar/` scratchpad with completed habitat experiments (Redox-in-rootless-Podman, Phases 1–5 complete). rusqlite bumped "for pesti-durable-objects integration." |
| **chitin** | Wayland compositor + web console | Phase 7c: JWT auth + mobile-responsive UI; control endpoint wired into compositor event loop (std UnixListener). |

---

## 2. Connections Worth Acting On (eventually)

### C1 — The inference-backend seam is half-built
`crates/orchestrator/src/backend/mod.rs` defines the `InferenceBackend` trait with exactly one implementation: `BackendKind::UnslothStudio`. Its own doc comment says *"Native inference was moved to the PESTI portable execution substrate"* — but there is no PESTI backend in crabjar (grep finds only comment-level mentions). Meanwhile pesti-server already speaks OpenAI-compatible HTTP (`/v1/chat/completions`, `/v1/models`) plus model load/unload endpoints, and `lm_studio_client` already abstracts endpoint variants (`endpoints::{anthropic, native, openai}`).

**Why it matters:** the stated goal is backend swapping (CUDA via Pesti vs CPU/Vulkan via llama-server) with agent-driven compute placement. The trait seam exists; the second implementation doesn't. This is the single highest-leverage cross-repo connection I found.

### C2 — Fleet placement triangle: three repos each hold one piece, none talk
- **home-lab** knows *what models exist where* (models-registry.toml, 121 entries).
- **riod** knows *what resources are free per node* (GPU/RAM registry; waypoint-routing spec wants resource awareness).
- **crabjar orchestrator** needs both to place compute — but `inference_servers.rs` discovers servers by probing hardcoded localhost ports (8080/8081/5000/11434) and knows nothing about the fleet.

The conductor (jambo:8091, already deployed; riod Phase 3.6 already talks to it) is the natural convergence point for registry + resource state → placement decisions.

### C3 — Orchestrator MCP client ↔ pesti-mcp-server
Stage 3 dynamic discovery means any MCP server can register and its tools appear without restart. `pesti-mcp` (structural tokenizer + sandbox proxy) exists today. Registering it is the cheapest possible end-to-end test of the whole MCP loop across repos — and a realistic first consumer beyond Hermes itself.

### C4 — riod Phase 4.1 (waypoint routing) prerequisites appear met
The spec lists prerequisites: crabjar WAYPOINT-SYSTEM core phases 1–2 (shipped v0.14.0), FLEET_COORDINATION_SPEC implemented (Phase 3.6 committed), conductor running (it is). Nothing in riod's git log suggests Phase 4.1 has started. Cross-repo work is unblocked — worth confirming with Dustin before anyone builds on it.

### C5 — Three isolation substrates, no shared contract
crabjar (`vm/`, `host/`), mirror-lab habitats (Redox-in-Podman, completed experiment with a habitat *contract*), and riod-unkernel (WASM VMs) are three different isolation tiers being developed independently. The habitats-contract idea from mirror-lab's spec could generalize; at minimum these should be documented as complementary tiers rather than rediscovered separately.

---

## 2b. Research Node — Grover's Quantum Gym (`experiments/shor-grover-exploration`)

35+ executable "stations" (Ada Lovelace → Ring-LWE, Dec 2026): each runs real computations and prints real numbers, no slides. Plus a Lean formalization layer (`lean/`: HSPSkeleton, ShorSkeleton, KvCacheCompress, VPvsVNP, SimpleTMToFinTM2) and a `papers/` reference corpus (incl. Anthropic formal-math PR #51 copies). Pattern: **Lean proves correctness, Rust checkpoints test while proofs are incomplete.** The repo dogfoods lab tooling (`.crabjar_config.toml`, guard.db).

Two confirmed cross-repo seams — not thematic adjacency, actual citations both directions:

- **C6 — Gym → pesti KV-cache compression.** `pesti/specs/KV-CACHE-COMPRESSION.md` names `experiments/shor-grover-exploration/lean/KvCacheCompress.lean` as its formalization baseline (periodic-anchor error bounds: E(t) ≤ dist_to_anchor·δ/2). The GTD station (geodesic tensor diffusion, validated on real Qwen2.5-0.5B inference data — 90% MSE reduction, Ricci=-9.10) fed `pesti/specs/GTD-AWARE-KV-CACHE-COMPRESSION.md` (Dec 6 draft) and a working example at `pesti-runner/examples/delta_kvcache_geodesic_attention.rs`. Full loop: curiosity → math → Lean proof → engineering spec → runnable pesti code.
- **C7 — Gym → fleet training pipeline.** `src/ml_export.rs` emits SFT JSONL (40 records/run across Grover/Shor/harmonic/prime-spectrum stations, all with *independently verifiable ground truth*) to `~/training-data-dump/gym_data/`, consumed by `run_training_on_ftw3.sh` → ftw3 Unsloth Studio. Relevant to pesti-jev-training and the unsloth-studio-rust-rewrite work. The verifiable-ground-truth property is the valuable part: SFT data whose answers can be re-checked mechanically, not just plausibly-worded.

Also noted: `matmul_exponent.rs` station tracks ω ≤ 9/4 (OpenAI Math Family 107, Lean-verified Nov 2026) and frames the theory-vs-practice gap for LLM GEMMs — context for pesti's kernel work. Ring-LWE station tracks the post-PQC quantum threat landscape (research horizon, no action implied). The Riemann station's epistemic hygiene ("18 observations is not a statistical validation of GUE… exploratory, not proof") matches mirror-lab's "every abstraction carries its own doubt" principle.

**Deep-dive findings (2026-12-10, GTD station run + pesti artifact verification):**

- Station runs clean (`cargo run --bin shor-grover-exploration -- --station geodesic_tensor_diffusion`). Demo 5's real-data numbers are hardcoded checkpoints from pesti's Dec 6 run — they match `pesti/compression_results/gtd_metric_aware_comparison.json` exactly (90.81% MSE reduction, step=0.02, 8 layers).
- **The mechanism is confirmed by the per-layer data:** improvement tracks delta-variance non-uniformity (CV). Layer 0 (CV=1.487): 0.533 → 0.0006 MSE (~850×); layer 9 (CV=0.243): only 13.7%. At step=0.05 uniform is already lossless → zero benefit. GTD is a high-compression-mode feature, not a universal win — pesti's spec says exactly this, good epistemics on both sides.
- **Open question in Demo 3 (linear chart / Proposition 13):** GTD estimate came out near-isotropic ([[0.102, -0.001], [-0.001, 0.061]], ratio ~1.7) where the exact cometric A·Aᵀ is strongly anisotropic ([[4.25, 0.35], [0.35, 0.49]], ratio ~9.4). The unit test passes only because its tolerance is "eigenvalue ratio within factor of 3" — shape recovery is not actually validated. Likely cause: the h-normalized Gaussian kernel (h = max k-NN distance) compresses anisotropy; the paper's Prop 13 may assume diffusion-distance neighborhoods or fixed bandwidth instead of Euclidean k-NN. Recorded as a finding, NOT acted on (freeze). Worth a follow-up session: re-run Demo 3 with fixed bandwidth and/or graph distances and see if anisotropy recovers.
- Extension 3 highlight: metric moments span **635,445×** across dimensions (min 0.0027, max 1693.5) — the geometric case for non-uniform quantization is overwhelming; Euclidean attention overestimates consecutive-key similarity by ~0.034 systematically.
- Extension 4 highlight: mean Ricci scalar **-9.10** (hyperbolic-like) → curvature-aware bound 57% tighter than linear, still valid at 100% of positions with RMSE 0.0. KV trajectories damp errors rather than accumulate — that's *why* delta compression works at all.
- pesti implementation status: Phase 1–4 all have runnable examples (`delta_kvcache_{metric_aware,e2e_gtd,embedding_distortion,geodesic_attention,curvature_bounds}.rs`) plus src-level code in `kernel/delta_kvcache.rs`, `transformer/model.rs`, `model.rs`. Uniform steps remain the default; GTD is opt-in for aggressive compression.
- Fleet implication (idea, not action): compression mode is a natural per-node placement decision — lossless-uniform on VRAM-rich nodes (ftw3), metric-aware-delta on memory-constrained ones (artix-box, sovnode). Crabjar's orchestrator could carry that policy once the backend seam (C1) exists.

---

## 3. Drift Observations (recorded, NOT acted on)

Per "don't change anything yet" — these are noted for a future drift-governance pass:

- **D1:** `specs/ACTIVE/MCP-INTEGRATION.md` says "Stage 1 complete; Stages 2–3 planned," but Stage 2–3 commits landed today (`9b839e4`, `daa6f8b`). It also describes a design (JSON config file) that diverges from `specs/ORCHESTRATOR-MCP-INTEGRATION-SPEC.md` (TOML config, prefixed tool names). Two overlapping MCP specs; unclear which is authoritative.
- **D2:** riod's `AGENTS.md` phase table lists Phases 2/3 as "Planned," but its git log shows Phase 3.6 and 3.7 work committed.
- **D3:** `specs/criteria/` contains kebab-case/snake_case duplicate pairs (`api-surface-documentation.json` vs `api_surface_documentation.json`; `error-handling-adequacy.json` vs `error_handling_adequacy.json`).
- **D4:** `specs/README.md` declares the folder ADR-only (Nygard template), but it also holds feature specs and `ACTIVE/`/`PLANNING/` subdirs. The declared convention doesn't match practice.

---

## 4. Idea Backlog

Each filtered through the crabjar prioritization rule: *does crabjar fail today because this is missing, or does a specific blocked task get unblocked?*

| # | Idea | Blocked task it unblocks | Rough shape |
|---|------|--------------------------|-------------|
| I1 | `BackendKind::Pesti` implementation | Agents can't run CUDA inference through the orchestrator; every session pins to Unsloth Studio. Backend-swap goal (pesti vs llama-server) is unreachable today. | pesti-server is OpenAI-compatible → likely a config/endpoint variant in `lm_studio_client` plus use of `/v1/models/load|unload` for model management. Smallest real step first. **Spec:** `specs/PLANNING/pesti-inference-backend.md` (2026-12-10; seam verified — `InferenceBackend` trait + `BackendKind` enum exist, pesti-server routes confirmed). |
| I2 | Registry-aware server discovery | "Route this task to a model that exists on a node with a free GPU" is impossible; discovery is localhost-only probing. | Load home-lab `models-registry.toml` as a discovery source in `inference_servers.rs`; later intersect with riod `resources.available`. Serve via conductor so all nodes share one view. |
| I3 | MCP health checks + reconnect | Long-running orchestrator sessions over tailnet (e.g. conductor on jambo) hit dead-server failures with no recovery; tools stay registered after a server dies. Stage 3's "start/stop servers changes tools without restart" is only half-true. | Listed as a known limitation in ORCHESTRATOR-MCP-INTEGRATION-SPEC.md; now that stages 1–3 are real, this is the top hardening gap. **Spec:** `specs/PLANNING/mcp-resilience.md` (2026-12-10). |
| I4 | Tool-name collision policy | Two MCP servers exposing the same tool name silently shadow each other — will bite as soon as a second server registers (see C3). | Open question #1 in the MCP spec. Decide: prefix, reject-at-register, or last-wins — before more servers join. |
| I5 | Habitat tier documentation/abstraction | Only relevant if vm/host work resumes; otherwise theoretical. | Document crabjar-vm / mirror-lab-habitats / riod-unkernel as tiers; optionally unify behind the habitats contract from mirror-lab's completed spec. Lowest priority. |
| I6 | Decay-as-teacher retention learning | KV compression is static variance-based (`PerDimQuantizer` + `MetricEstimator` in pesti `delta_kvcache.rs`); no feedback from downstream impact, so retention can never improve. Learned retention from decay traces turns compression into an active probe and feeds the fleet placement policy (compression mode per node). | Phase A: instrument pesti `MetricEstimator` with temporal-evolution logging (M_ii(t) per layer/dim over decode steps) → JSONL traces in gym `ml_export` format. Phase B: utility-label harness (perplexity / attention-mass delta when dims are dropped). Phase C: analytical retention policy from decay rates, then a learned head. Full direction: `pesti/specs/LEARNED-RETENTION-FROM-DECAY.md`. |

---

## 5. What I Did NOT Do

- No source, config, CI, or existing-doc changes. This file is the only write this session.
- Not committed — left untracked for review. Rename/move/commit as preferred (repo conventions suggest a descriptive name under `specs/` or `specs/PLANNING/`; I used `spec.md` literally per instruction).
- No fleet machines touched; all findings are from local repo state and git history.

*— end of first-pass notes. Plenty left to explore: crabjar guard/telemetry crates, mirror-log event format, chitin web-console API, the two ~600KB session dumps in `~/projects/data/`.*