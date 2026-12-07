# OPENHUMAN-ENGINE-INTEGRATION.md — OpenHuman as CrabJar Execution Engine

**Status:** ACTIVE — Phase 1 (spike)
**Created:** 2026-12-06
**Goal:** Use OpenHuman (`openhuman-embed`) as the execution engine behind CrabJar's safety/observability layer, replacing the current `hermes-wrapper` subprocess pattern.

## Why

- OpenHuman claims 3x faster than Hermes on SWE-bench (19.8s vs 58.5s median, 167k vs 482k tokens)
- RLM token compression + Jev tool search are proven efficiency wins
- Library-first design (`openhuman-embed`) allows tight integration with CrabJar's guard layer
- License compatible: GPL-3.0 (OpenHuman) ↔ AGPL-3.0 (CrabJar)

## Architecture

```
┌─────────────────────────────────────────────────────────┐
│  CrabJar Host                                           │
│                                                         │
│  ┌──────────────┐    ┌──────────────────────────────┐   │
│  │ Guard Layer  │◄──►│ crabjar-openhuman-engine     │   │
│  │ (trust,      │    │                              │   │
│  │  annealing)  │    │  ┌────────────────────────┐  │   │
│  └──────────────┘    │  │ openhuman-embed        │  │   │
│                      │  │ (Runtime + Agent)      │  │   │
│  ┌──────────────┐    │  │                        │  │   │
│  │ Telemetry    │◄───┤  │  RLM compression       │  │   │
│  │ (DAGR, OTel) │    │  │  Jev tool search       │  │   │
│  └──────────────┘    │  │  MCP + skills          │  │   │
│                      │  └────────────────────────┘  │   │
│  ┌──────────────┐    │                              │   │
│  │ Conductor    │◄───┤  Tool calls intercepted     │   │
│  │ (fleet)      │    │  through CrabJar guard      │   │
│  └──────────────┘    └──────────────────────────────┘   │
└─────────────────────────────────────────────────────────┘
```

## Integration Points

### 1. New Crate: `crates/crabjar/crabjar-openhuman-engine`

**Dependencies:**
- `openhuman-embed` (git: https://github.com/tinyhumansai/openhuman, branch: main)
- `crabjar-guard` (trust layers, execution gating)
- `crabjar-telemetry` (DAGR spans, OpenTelemetry)
- `crabjar-tool-registry` (tool discovery)

**Public API:**
```rust
/// Engine that runs agent turns through OpenHuman core.
pub struct OpenHumanEngine {
    runtime: Arc<CoreRuntime>,  // from openhuman-embed
    guard: GuardClient,         // CrabJar trust layer
    telemetry: TelemetrySink,   // CrabJar observability
}

impl OpenHumanEngine {
    /// Create engine with CrabJar safety/observability wrapping.
    pub async fn new(config: EngineConfig) -> Result<Self, EngineError>;
    
    /// Run a single agent turn with guard interception.
    pub async fn run_turn(&self, input: TurnInput) -> Result<TurnOutput, EngineError>;
    
    /// Register CrabJar tools into OpenHuman's tool system.
    pub async fn register_crabjar_tools(&mut self, registry: &ToolRegistry);
    
    /// Get observability handle for this engine instance.
    pub fn observer(&self) -> EngineObserver;
}
```

### 2. Guard Integration Strategy

OpenHuman has its own approval gate. CrabJar's guard adds:
- **Trust layers** (0-3): Earned through execution history, decays over time
- **Annealing**: Confidence in past decisions fades
- **Scope isolation**: Per-agent execution boundaries

**Strategy:** Dual-gate
1. OpenHuman's approval gate runs first (fast path for trusted ops)
2. CrabJar guard post-processes: updates trust scores, logs to DAGR, enforces scope
3. For destructive ops (trust layer < required), CrabJar guard can override OpenHuman's approval

### 3. Telemetry Integration

- Use `Completer::physical_observer` callback for inference events
- Map OpenHuman turn events → CrabJar DAGR spans
- Feed completion data into `crates/train/*` pipeline
- Engine-level metrics: token usage, tool calls, guard overrides

### 4. Conductor Integration

Conductor spawns OpenHuman instances via the engine crate:
```rust
let engine = OpenHumanEngine::new(EngineConfig {
    profile: WorkerProfile::FleetWorker,
    guard_scope: Scope::worker(node_id),
    telemetry_sink: conductor_telemetry,
}).await?;
let result = engine.run_turn(TurnInput { objective, context }).await?;
```

## Phases

### Phase 1: Spike (this week)
- [ ] Add `openhuman-embed` as git dependency in workspace
- [ ] Create `crabjar-openhuman-engine` crate skeleton
- [ ] Get a basic turn running through OpenHuman with CrabJar telemetry
- [ ] Verify license compatibility at link time

### Phase 2: Guard Integration
- [ ] Implement dual-gate (OpenHuman approval + CrabJar guard)
- [ ] Trust layer updates from OpenHuman tool calls
- [ ] Scope enforcement across engine boundary

### Phase 3: Tool Registration
- [ ] Register CrabJar tools into OpenHuman's MCP/skills system
- [ ] Verify Jev tool search can find CrabJar tools
- [ ] Compare tool routing accuracy (Jev vs CrabJar's current model_routing)

### Phase 4: Conductor + Fleet
- [ ] Conductor spawns OpenHuman workers via engine crate
- [ ] Telemetry aggregation across fleet
- [ ] Training data extraction from OpenHuman runs

## Risks

1. **`openhuman-embed` not on crates.io** — must use git dependency. Mitigation: pin to commit hash, monitor for publication.
2. **GPL-3.0 linking** — AGPL-3.0 CrabJar can link GPL-3.0 code without issue (AGPL is superset). No copyleft escalation.
3. **API instability** — OpenHuman is early beta. Mitigation: isolate behind `crabjar-openhuman-engine` trait boundary; if API breaks, only one crate changes.
4. **Feature drift** — CrabJar may need features OpenHuman doesn't have (trust layers, annealing). Mitigation: dual-gate design keeps CrabJar's safety logic independent of OpenHuman's internals.

## Decision Log

- 2026-12-06: Chose Option 1 (OpenHuman as execution engine) over Option 2 (reimplement efficiency wins in host-agent). Rationale: faster to ship, test real-world behavior before investing in reimplementation.
