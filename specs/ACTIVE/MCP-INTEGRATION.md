# MCP Integration — 3-Stage Roadmap

## Overview

Integrate the orchestrator with external Model Context Protocol (MCP) servers to extend its tool surface without recompilation. The orchestrator acts as an MCP **client**, connecting to stdio-based MCP server processes and routing tool calls to them when no local tool matches.

**Status:** Stage 1 complete, Stages 2-3 planned.

---

## Stage 1: MCP Client Pool (COMPLETE)

### Goal
Connect to external MCP servers as a client and route tool calls to them when no local tool matches.

### Architecture

```text
Orchestrator (MCP Client)
  ├── McpPool (manages connections + tool registry)
  │     ├── McpClient ──stdio──▶ MCP Server 1 (e.g., filesystem tools)
  │     ├── McpClient ──stdio──▶ MCP Server 2 (e.g., database tools)
  │     └── ...
```

### Design Decisions

1. **Stdio transport only** — child process spawning via `TokioChildProcess`. HTTP/SSE transports can be added later without changing the pool API.
2. **Lazy initialization** — MCP servers are spawned at orchestrator startup from config, not on first tool call. Config file is optional (graceful degradation to empty pool).
3. **Tool name routing** — each server's tools are prefixed with its sanitized name to avoid collisions (e.g., `fs_read_file` vs `db_query`).
4. **Failure isolation** — a failed MCP server doesn't crash the orchestrator. Tool calls fall back to local tools or return an error response.
5. **JSON config format** — `config/mcp_servers.json` with servers array. Chosen over TOML because serde_json is already a dependency and matches the rest of the orchestrator's config handling.

### Implementation

- **File:** `crates/orchestrator/src/mcp_client.rs`
- **Types:**
  - `McpServerConfig` — name, command (PathBuf), args, cwd, timeout_secs
  - `McpClient` — wraps a running `RunningService<RoleClient, ()>` + discovered tools
  - `McpPool` — HashMap of clients + tool registry mapping prefixed names to (server, raw_tool)
  - `McpError` — SpawnFailed, InitFailed, ToolDiscoveryFailed, Timeout, CallFailed, AlreadyConnected, NotConnected, ToolNotFound
- **Key methods:**
  - `McpClient::connect(config)` — spawn process, init MCP handshake, discover tools
  - `McpPool::connect(config)` — connect + register prefixed tools
  - `McpPool::call_tool(prefixed_name, args)` — route to correct server, return (server_name, result_text)
  - `McpPool::has_tool()` / `find_server_for_tool()` / `list_tools()` — registry queries
- **Integration point:** `main.rs` `initialize_mcp_pool()` reads `config/mcp_servers.json`, returns `Arc<Mutex<McpPool>>` in AppState. Tool execution checks MCP pool before returning "tool not found".

### Config Format

```json
{
  "servers": [
    {
      "name": "filesystem",
      "command": "/usr/bin/npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "/home/user"],
      "timeout_secs": 30
    },
    {
      "name": "database",
      "command": "/opt/mcp/db-server",
      "args": ["--dsn", "sqlite:///data/app.db"],
      "cwd": "/opt/mcp",
      "timeout_secs": 60
    }
  ]
}
```

### Testing

Unit tests in `mcp_client.rs`:
- Pool operations (empty, has_tool, find_server, list_tools)
- Error display formatting
- Text content extraction from ContentBlock arrays
- Name sanitization
- Default timeout value

### Known Limitations

- No reconnection logic — if a server dies, its tools remain in the registry but calls fail. Stage 2 should add health checks.
- No streaming tool results — only final text is returned.
- Single-threaded per-server (Mutex) — concurrent calls to the same server serialize. Acceptable for now; can be relaxed to per-call connections if needed.

---

## Stage 2: Expose Typestate Lifecycle as MCP Tools (PLANNED)

### Goal
Make the orchestrator's typestate agent lifecycle discoverable and callable by **external** MCP clients (e.g., Hermes, Zed, other agents). The orchestrator becomes an MCP **server** that exposes its lifecycle state machine as tools.

### Tools to Expose

| Tool Name | Description | Maps To |
|-----------|-------------|---------|
| `agent_plan` | Create a multi-step execution plan from a goal | Idle → Planning transition |
| `agent_execute` | Execute the current plan step-by-step | Planning → Executing |
| `agent_status` | Query current lifecycle state and progress | Read-only state inspection |
| `agent_cancel` | Cancel current execution, return to Idle | Any → Idle (with cleanup) |
| `agent_history` | List recent completed/cancelled runs | Telemetry query |

### Design Considerations

- **Bidirectional MCP:** The orchestrator will run both an MCP client pool (Stage 1) and an MCP server endpoint. These are independent — the server exposes lifecycle tools, the client consumes external tools during execution.
- **Transport:** SSE or stdio for the server side. SSE preferred for remote access; stdio for local agent integration (Zed).
- **State safety:** Typestate guarantees prevent invalid transitions at compile time. The MCP tool layer must map JSON requests to the typestate API without bypassing it — no raw state mutation.
- **Auth:** Reuse existing API key auth from Axum layer. MCP server endpoint sits behind the same auth middleware.

### Dependencies on Stage 1

None directly — this is a separate code path (MCP server vs client). However, sharing the `rmcp` dependency and understanding of the protocol from Stage 1 reduces integration risk.

---

## Stage 3: Tool Discovery via MCP Registry (PLANNED)

### Goal
Enable dynamic tool discovery: the orchestrator queries an MCP registry service to find available tools at runtime, without hardcoded config. Supports hot-adding/removing MCP servers without restart.

### Architecture

```text
Orchestrator
  ├── McpPool (Stage 1 — active connections)
  ├── McpRegistryClient (Stage 3 — discovery)
  │     └── queries registry for available servers + capabilities
  └── Tool Router
        ├── local tools (crabjar tool_registry)
        ├── MCP pool tools (prefixed, from config)
        └── dynamic MCP tools (from registry, hot-loaded)
```

### Features

- **Registry protocol:** Define a simple discovery API (or use an existing one like the OpenAI function calling registry pattern). Registry returns server metadata: name, command, args, capabilities, health endpoint.
- **Hot reload:** Poll registry periodically or watch for changes. New servers get connected via `McpPool::connect()` without orchestrator restart. Removed servers get disconnected cleanly.
- **Capability filtering:** Only connect to servers that provide tools the orchestrator actually needs (based on current agent plans). Avoids spawning 20 MCP servers when only 3 are relevant.
- **Health checks:** Periodic ping to connected servers. Auto-reconnect on failure with exponential backoff. Remove from registry if repeatedly unhealthy.

### Dependencies on Stages 1-2

- Requires Stage 1's `McpPool` API to be stable (connect/disconnect/call_tool).
- Benefits from Stage 2's MCP server experience for protocol consistency.

---

## Success Criteria

| Stage | Done When |
|-------|-----------|
| 1 | Orchestrator compiles, loads MCP config at startup, routes prefixed tool calls to external servers, unit tests pass |
| 2 | External agent can call `agent_plan` via MCP and see the orchestrator transition through its typestate lifecycle |
| 3 | Adding a new MCP server to the registry makes its tools available in the orchestrator within 60s without restart |

---

## Risk Assessment

- **Process management:** Spawning/unspawning child processes for MCP servers needs careful cleanup. Mitigated by rmcp's DropGuard (Stage 1) and health checks (Stage 3).
- **Security:** External MCP servers execute arbitrary code. They run as the orchestrator's user with its permissions. Future consideration: sandbox MCP server processes (crabjar-sandbox integration).
- **Protocol drift:** rmcp version changes may break the API. Mitigated by pinning rmcp version and having unit tests that exercise the actual API surface.
