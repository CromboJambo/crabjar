# Integrating Hermes Agent with CrabJar

CrabJar provides structured Rust tools that agents consume through MCP (Model Context Protocol).
This guide covers connecting Hermes Agent to CrabJar's tool ecosystem.

## Architecture

```
Hermes Agent (Python)          CrabJar Tools (Rust)
┌─────────────────┐    MCP     ┌─────────────────────┐
│  hermes-agent   │◄──────────►│  crabjar-core-mcp   │  ← core tools (state, exec, guard)
│  (CLI/TUI/GW)   │    stdio   │  analyze-mcp-server │  ← code/JS/firmware analysis
│                 │            │  crabjar-compress-mcp│  ← knowledge compression
│  config.yaml    │    MCP     │  crabjar-unsloth-mcp│  ← training data management
│  mcp_servers:   │◄──────────►│  crabjar-code-audit │  ← security audit
└─────────────────┘    stdio   │  crabjar-herdr-mcp  │  ← terminal multiplexer control
                               │  + more             │
                               └─────────────────────┘
```

Hermes Agent's built-in MCP client:
1. Reads `mcp_servers` from `~/.hermes/config.yaml`
2. Spawns each server as a subprocess (stdio transport)
3. Discovers tools via MCP `list_tools()`
4. Registers them as `mcp_{server}_{tool}` — available in every conversation

## Prerequisites

```bash
# Build CrabJar MCP servers
cd ~/projects/active/crabjar
cargo build --release \
  -p crabjar-core-mcp \
  -p analyze-mcp-server \
  -p crabjar-compress-mcp \
  -p crabjar-unsloth-mcp \
  -p crabjar-code-audit-mcp \
  -p crabjar-herdr-mcp
```

Binaries land in `target/release/`.

## Option 1: Setup Wizard (Recommended)

The `crabjar-setup` TUI discovers available tools and writes the config for you:

```bash
cargo run --release -p crabjar-setup
```

The wizard will:
1. Scan for CrabJar MCP server binaries on PATH and in `target/release/`
2. Show a selectable list of discovered tools with descriptions
3. Generate the `mcp_servers` config section
4. Merge into your existing `~/.hermes/config.yaml` (preserving other settings)
5. Verify each connection by calling `list_tools()`

## Option 2: Manual Configuration

Add entries to `~/.hermes/config.yaml` under `mcp_servers`:

```yaml
mcp_servers:
  crabjar-core:
    command: "/home/crombo/projects/active/crabjar/target/release/crabjar-core-mcp"
    timeout: 120
    connect_timeout: 30

  analyze:
    command: "/home/crombo/projects/active/crabjar/target/release/analyze-mcp-server"
    timeout: 300
    connect_timeout: 60

  compress:
    command: "/home/crombo/projects/active/crabjar/target/release/crabjar-compress-mcp"
    timeout: 120

  unsloth:
    command: "/home/crombo/projects/active/crabjar/target/release/crabjar-unsloth-mcp"
    timeout: 300
    env:
      UNSLOTH_API_URL: "http://ftw3:8081"

  code-audit:
    command: "/home/crombo/projects/active/crabjar/target/release/crabjar-code-audit-mcp"
    timeout: 600
    connect_timeout: 60

  herdr:
    command: "/home/crombo/projects/active/crabjar/target/release/crabjar-herdr-mcp"
    timeout: 120
```

Restart Hermes Agent after changes. Tools appear as `mcp_crabjar_core_*`, `mcp_analyze_*`, etc.

## Available MCP Servers

| Server | Binary | What it provides | Typical timeout |
|--------|--------|------------------|-----------------|
| **crabjar-core** | `crabjar-core-mcp` | State management, exec pipeline, guard gating, trust layers | 120s |
| **analyze** | `analyze-mcp-server` | Code/JS/firmware/HAR/APK binary analysis (8 analyzers) | 300s |
| **compress** | `crabjar-compress-mcp` | Knowledge compression pipeline | 120s |
| **unsloth** | `crabjar-unsloth-mcp` | Training data management, fine-tuning jobs | 300s |
| **code-audit** | `crabjar-code-audit-mcp` | Security audit of code/binaries/webapps | 600s |
| **herdr** | `crabjar-herdr-mcp` | Terminal multiplexer control (sessions, panes) | 120s |
| **usage-history** | `crabjar-usage-history-mcp` | Tool usage telemetry and history | 60s |
| **kdeconnect** | `kdeconnect-mcp` | KDE Connect device integration | 60s |
| **ssh-file** | `ssh-file-mcp` | Remote file operations over SSH | 120s |
| **bitwarden** | `bitwarden-mcp` | Password manager integration | 60s |
| **phone** | `phone-mcp` | Phone device control (Pixel 9a) | 120s |

## Tool Naming Convention

When CrabJar tools are available in Hermes, they're prefixed with the server name:

```
mcp_crabjar_core_state_list       → list state documents
mcp_crabjar_core_exec             → execute command through guard pipeline
mcp_analyze_analyze_code          → analyze source code
mcp_analyze_analyze_binary        → analyze compiled binary
mcp_compress_compress             → compress knowledge corpus
mcp_unsloth_list_datasets         → list training datasets
mcp_code_audit_audit_code         → security audit of code
mcp_herdr_pane_list               → list terminal panes
```

## Verification

After configuration, verify the connection:

```bash
# Check that Hermes can see the tools
hermes chat -q "List all available mcp_crabjar_core_ tools"

# Or check MCP status directly
hermes doctor --mcp
```

If a server fails to connect:
1. Verify the binary path is correct and executable
2. Run the binary manually to check for errors: `./target/release/crabjar-core-mcp`
3. Check `connect_timeout` — first startup can be slow while dependencies load
4. Look at Hermes logs in `~/.hermes/logs/`

## Per-Profile Configuration

Each Hermes profile has its own config at `~/.hermes/profiles/<name>/config.yaml`.
To give different profiles access to different CrabJar tools, add `mcp_servers`
entries to each profile's config independently.

## Updating After Crates Changes

When you modify CrabJar MCP server code:

```bash
# Rebuild
cargo build --release -p <server-crate>

# Restart Hermes Agent (MCP connections are not hot-reloaded)
# Tools will be re-discovered on next startup
```

Note: The config.yaml path points to the binary location. If you rebuild in place,
no config change is needed — just restart Hermes.
