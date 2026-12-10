# Orchestrator MCP Integration Spec

**Date**: 2026-12-09
**Status**: Proposed
**Related Specs**: TYPESTATE-AGENT-LIFECYCLE-SPEC.md, RUSTC_ARCHITECTURE_LESSONS.md
**Prerequisite**: Typestate agent lifecycle (implemented, 128/128 tests passing)

## 1. Executive Summary

The orchestrator's typestate execution loop currently routes tool calls through two paths: the tool registry DB (registered binaries) or a hardcoded dispatch table of 28 built-in handlers (`tools/mod.rs`). There is no path to call tools exposed by MCP servers — which are the primary mechanism other agents (Hermes, Codex, etc.) use to consume crabjar capabilities.

This spec defines three progressive stages for integrating the typestate execution loop with MCP tooling:

1. **Stage 1 — Orchestrator as MCP Client**: Typestate execution can call tools from external MCP servers
2. **Stage 2 — Typestate Lifecycle as MCP Tools**: External agents can trigger typestate-gated work through MCP
3. **Stage 3 — Dynamic Tool Discovery via MCP**: Tool availability determined by what MCP servers are running, not hardcoded lists

Each stage builds on the previous and is independently shippable.

## 2. Current Architecture

### Tool Execution Flow (Post-Typestate)

```
RunRequest { steps: [{ tool: "read_file", args: [...] }] }
    │
    ▼
handle_run → typestate Planning → Executing
    │
    ▼
execute_tool_call(function_name, args)
    │
    ├── 1. validate_tool_name() — path traversal/injection check
    ├── 2. Tool registry DB lookup (tool_registry/tool_registry.db)
    │       └── Found + available → execute_with_guard(binary_path)
    ├── 3. Built-in dispatch fallback (tools/mod.rs)
    │       └── match function_name { "read_file" => ..., "terminal" => ..., ... }
    └── 4. Unknown tool → Err("Unknown tool: {name}")
```

### MCP Servers in Workspace (All Server-Side Only)

| Crate | Tools Exposed | Purpose |
|-------|--------------|---------|
| `crabjar-core-mcp` | read_file, write_file, patch, search_files, terminal, web_search | Substrate file/OS tools |
| `crabjar-mcp-tool-registry` | list_tools, register_tool, query_tool, discover_tools, validate_tools, auto_register | Tool registry management |
| `crabjar-mcp-*` (10+) | Domain-specific (analyze, code-audit, huggingface, wolfram, etc.) | Specialized capabilities |

**Key gap**: Zero MCP client usage anywhere in the workspace. All rmcp usage is `features = ["server"]`.

## 3. Stage 1 — Orchestrator as MCP Client

### Goal

Typestate execution can route tool calls to external MCP servers when the tool isn't found in the built-in dispatch or registry. Guard/typestate safety enforced on all calls regardless of source.

### Design

#### 3.1 MCP Server Configuration

New config section in orchestrator startup (env vars or config file):

```toml
# .crabjar_config.toml or CRABJAR_MCP_SERVERS env (JSON array)
[mcp_servers]
core = { command = "crabjar-core-mcp", args = [] }
registry = { command = "crabjar-mcp-tool-registry", args = [] }
analyze = { command = "crabjar-mcp-analyze", args = [] }
```

Each entry spawns an MCP server as a child process with stdio transport (same pattern the servers already use: `rmcp::serve_server(server, (stdin, stdout))`).

#### 3.2 Tool Routing Hierarchy

Updated execution flow in `execute_tool_call`:

```
execute_tool_call(function_name, args)
    │
    ├── 1. validate_tool_name() — unchanged
    ├── 2. Built-in dispatch (tools/mod.rs) — checked FIRST (fastest path)
    ├── 3. Tool registry DB lookup — registered binaries
    ├── 4. MCP server routing — NEW
    │       └── For each configured MCP server:
    │           ├── tools/list → check if tool name exists
    │           └── tools/call → execute with args, return result
    └── 5. Unknown tool → Err("Unknown tool: {name}")
```

**Rationale for built-in first**: Built-in handlers are in-process (zero latency), already guard-integrated, and cover the common case. MCP is the extension path for tools not built into the orchestrator.

#### 3.3 MCP Client Implementation

New module: `crates/orchestrator/src/mcp_client.rs`

```rust
pub struct McpClientPool {
    servers: HashMap<String, McpServerConnection>,
}

pub struct McpServerConnection {
    name: String,
    client: Client<RoleServer>,  // rmcp client
    tools: Vec<ToolInfo>,        // cached from tools/list
    child: Child,                // spawned MCP server process
}

impl McpClientPool {
    pub async fn spawn(config: &McpConfig) -> Result<Self>;
    pub async fn list_tools(&mut self) -> HashMap<String, ToolInfo>;  // tool_name → which server
    pub async fn call_tool(&mut self, tool_name: &str, args: Value) -> Result<Value>;
    pub async fn shutdown(&mut self);
}
```

Key behaviors:
- **Lazy spawn**: MCP servers spawned on first use, not at orchestrator startup
- **Tool caching**: `tools/list` called once per server, cached with TTL (5 min) or invalidated on config change
- **Guard integration**: All MCP tool calls pass through `guard_tool_call()` before execution — same safety as built-ins
- **Timeout**: 60s default per MCP tool call (configurable), kill child on timeout
- **Error isolation**: One MCP server failing doesn't block others; errors returned to typestate loop for recovery

#### 3.4 Typestate Integration

The typestate execution loop (`handle_run`) needs no structural changes — it already calls `execute_tool_call()`. The MCP routing is transparent to the typestate layer:

```rust
// In handle_run, step execution (existing code path):
let result = execute_tool_call(&step.tool, &step.args, &store, &process_registry).await;
match result {
    Ok(output) => { /* record success in typestate */ }
    Err(e) => { /* ErrorSession::recover() or abort */ }
}
```

The only change is that `execute_tool_call` now has an additional routing path (MCP) before returning "Unknown tool".

#### 3.5 API Changes

**RunRequest** — no changes needed. Steps reference tools by name; routing is internal.

**New config**:
```rust
#[derive(Debug, Deserialize)]
pub struct McpServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_mcp_timeout")]
    pub timeout_s: u64,  // default 60
}

#[derive(Debug, Deserialize)]
pub struct McpConfig {
    #[serde(default)]
    pub servers: HashMap<String, McpServerConfig>,
}
```

**New endpoint** (optional, for observability):
- `GET /acp/mcp/tools` — list all tools available from configured MCP servers

### Stage 1 Deliverables

| Item | Description |
|------|-------------|
| `mcp_client.rs` module | Client pool with spawn/list/call/shutdown |
| Config loading | `.crabjar_config.toml` `[mcp_servers]` section + env var override |
| Routing update | `execute_tool_call` MCP fallback path |
| Guard integration | MCP calls pass through `guard_tool_call()` |
| Tests | Unit tests for routing, timeout, error isolation; integration test with real MCP server |
| Docs | Update orchestrator AGENTS.md with MCP client section |

### Stage 1 Risks

- **Process management**: Spawning/killing MCP child processes needs careful cleanup (signal handling, orphan prevention)
- **Schema mismatch**: MCP tool args are JSON objects; typestate steps pass `Vec<String>`. Need a conversion layer (JSON array → positional args mapping based on tool schema)
- **Security**: MCP servers run as child processes with full system access. Guard must validate all calls regardless of source.

## 4. Stage 2 — Typestate Lifecycle as MCP Tools

### Goal

External agents (Hermes, Codex, other crabjar instances) can trigger typestate-gated plan→execute→verify cycles through MCP tools. Makes the orchestrator a first-class citizen in MCP ecosystems.

### Design

#### 4.1 New MCP Server: `crabjar-mcp-orchestrator`

New crate (or binary target in orchestrator) exposing the typestate lifecycle as MCP tools:

```rust
#[tool_router(server_handler)]
impl OrchestratorMcpServer {
    #[tool(description = "Plan and execute a multi-step agent task with typestate safety. Returns session ID for tracking.")]
    async fn plan_and_execute(&self, params: Parameters<PlanExecuteRequest>) -> String;

    #[tool(description = "Check status of a running or completed typestate session.")]
    async fn session_status(&self, params: Parameters<SessionStatusRequest>) -> String;

    #[tool(description = "List recent typestate sessions with their final states.")]
    async fn list_sessions(&self, params: Parameters<ListSessionsRequest>) -> String;

    #[tool(description = "Submit verification criteria for a pending session.")]
    async fn submit_verification(&self, params: Parameters<VerificationRequest>) -> String;

    #[tool(description = "List tools available from all configured MCP servers (for planning).")]
    async fn list_available_tools(&self) -> String;
}
```

#### 4.2 Request/Response Types

```rust
pub struct PlanExecuteRequest {
    pub goal: String,
    pub steps: Vec<PlanStepInput>,  // same as RunRequest.steps
    #[serde(default)]
    pub verification_criteria: Option<Vec<String>>,
}

pub struct SessionStatusRequest {
    pub session_id: String,
}

pub struct ListSessionsRequest {
    #[serde(default = "default_limit")]
    pub limit: usize,
}
```

#### 4.3 Integration with Existing `/acp/run`

The MCP tools are thin wrappers over the same handler logic as `/acp/run`. No duplication — both paths call into the same typestate execution engine:

```
MCP plan_and_execute → handle_run_logic(goal, steps) → typestate lifecycle
/acp/run POST        → handle_run(req)              → typestate lifecycle  (same function)
```

### Stage 2 Deliverables

| Item | Description |
|------|-------------|
| `crabjar-mcp-orchestrator` crate/binary | MCP server exposing typestate lifecycle |
| Session persistence | Store session state in SQLite for status queries across restarts |
| Tests | Integration tests calling MCP tools against live orchestrator |

### Stage 2 Dependencies

- Stage 1 (MCP client capability for tool execution within plans)
- Session persistence (currently in-memory only)

## 5. Stage 3 — Dynamic Tool Discovery via MCP

### Goal

Tool availability determined by what MCP servers are running, not hardcoded lists or static registry DB. Agents can discover and use new tools without orchestrator restart.

### Design

#### 5.1 Discovery Flow

```
Orchestrator startup / config change
    │
    ▼
For each configured MCP server:
    ├── Spawn connection
    ├── tools/list → cache tool names + schemas
    └── Register in ToolRegistry DB (dynamic entries, marked source="mcp")
    │
    ▼
Periodic refresh (every 5 min or on health check failure):
    ├── Re-query tools/list
    ├── Diff against cache
    └── Update registry (add new, mark removed)
```

#### 5.2 Tool Resolution Priority (Final)

```
execute_tool_call(function_name, args)
    │
    ├── 1. validate_tool_name()
    ├── 2. Built-in dispatch (tools/mod.rs) — always available, zero latency
    ├── 3. MCP server routing (Stage 1) — dynamic, schema-validated
    ├── 4. Tool registry DB binaries — registered external tools
    └── 5. Unknown tool → Err with suggestions from fuzzy match
```

Note: Priority shifts from Stage 1 (registry before MCP) to Stage 3 (MCP before registry) because MCP tools have validated schemas and are the preferred extension path. Registry binaries become the fallback for legacy tools.

#### 5.3 Schema-Aware Argument Conversion

With tool schemas available from `tools/list`, the orchestrator can:
- Validate args against schema before calling
- Provide helpful error messages when args don't match
- Auto-convert between `Vec<String>` (typestate format) and JSON objects (MCP format) based on parameter names

### Stage 3 Deliverables

| Item | Description |
|------|-------------|
| Discovery daemon | Background task polling MCP servers for tool changes |
| Schema validation | Args validated against tool schema before execution |
| Fuzzy matching | Unknown tool errors suggest closest available tools |
| Registry sync | Dynamic MCP entries synced to ToolRegistry DB |

### Stage 3 Dependencies

- Stages 1 and 2
- Stable tool naming conventions across MCP servers (avoid collisions)

## 6. Implementation Order

```
Stage 1 (now)          Stage 2              Stage 3
─────────────          ───────              ───────
mcp_client.rs    ──►   OrchestratorMcpServer ──►  Discovery daemon
Config loading       Session persistence      Schema validation
Routing update       MCP tool wrappers        Fuzzy matching
Guard integration    Integration tests        Registry sync
Tests + docs
```

Estimated effort:
- Stage 1: 2-3 days (client pool, routing, config, tests)
- Stage 2: 1-2 days (MCP server wrapper over existing handlers)
- Stage 3: 1-2 days (discovery daemon, schema validation)

## 7. Open Questions

1. **Tool name collisions**: If two MCP servers expose a tool with the same name, which wins? Options: first-configured wins, require namespacing (`server.tool`), or reject at config time.
2. **Auth for MCP servers**: Current servers have no auth (local stdio). If we ever support remote MCP servers over HTTP, need token handling.
3. **Streaming results**: Some tools produce large output. Should MCP calls support streaming like `/acp/run` SSE?
4. **Tool deprecation**: How to gracefully handle MCP servers that remove tools while sessions are running?

## 8. Success Criteria

**Stage 1 complete when**:
- Typestate execution can call a tool from `crabjar-core-mcp` (e.g., `read_file`) via MCP routing
- Guard still enforces safety on MCP-routed calls
- One failing MCP server doesn't block other tools
- All existing tests pass + new MCP client tests

**Stage 2 complete when**:
- External agent can call `plan_and_execute` via MCP and get a typestate-gated result
- Session status queryable across process restarts

**Stage 3 complete when**:
- Starting/stopping an MCP server changes available tools without orchestrator restart
- Args validated against schema before execution
- Unknown tool errors suggest closest matches
