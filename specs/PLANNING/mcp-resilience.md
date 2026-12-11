# MCP Resilience: Health Checks, Reconnect, Backoff

**Status:** Proposed  
**Date:** December 10, 2026  
**Author:** Agent (scoped from user direction)  
**Related:** `specs/spec.md` §4 I2/I3, `ORCHESTRATOR-MCP-INTEGRATION-SPEC.md` (Stages 1–3 complete)

## Problem Statement

The orchestrator acts as an MCP client to pesti-mcp-server and other servers over tailnet. Connection
drops are a matter of when, not if (tailnet rekeys, server restarts, laptop sleep). Verified
2026-12-10: `mcp_client.rs` contains no reconnect, health-check, retry, backoff, or heartbeat
handling — a dropped connection currently means a dead session requiring manual intervention.

## Approach (high level)

1. **Health probing**: periodic lightweight liveness check per connected server (tools/list ping or
   server health endpoint where available).
2. **Reconnect with exponential backoff + jitter**: automatic re-establishment on drop; cap attempts,
   surface state.
3. **Tool-list resync on reconnect**: Stage 3 dynamic discovery makes tool availability a moving
   target; refresh after every reconnect so stale tool lists don't cause confusing "tool not found"
   errors.
4. **In-flight semantics**: typed error for tool calls that fail mid-disconnect; decide retry-once vs
   fail-fast per call class (idempotent reads vs side-effecting writes).

## Acceptance Criteria

- Orchestrator session survives an MCP server restart without manual intervention and recovers tool
  availability automatically.
- Connection state is observable (session status / log events; a mirror-log event on
  disconnect/reconnect would fit the fleet pattern).
- No silent failures: every drop produces a typed, logged outcome.

## Non-Goals

- Multi-server failover routing (one server's death doesn't reroute to another).
- Auth/token rotation for MCP connections.
- Transport-level tuning (keepalive intervals etc.) beyond what reconnect requires.

## Notes

- Scope boundary: this hardens the client side of `ORCHESTRATOR-MCP-INTEGRATION-SPEC.md` Stages 1–3;
  it does not change their semantics.
- If the underlying MCP crate already provides reconnect primitives, prefer wrapping over
  hand-rolling — verify during implementation.