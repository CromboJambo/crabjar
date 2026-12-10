//! MCP (Model Context Protocol) client integration for the orchestrator.
//!
//! This module implements Stage 1 of the MCP integration roadmap:
//! connecting to external MCP servers as a client and routing tool calls
//! to them when no local tool matches.
//!
//! ## Architecture
//!
//! ```text
//! Orchestrator (MCP Client)
//!   ├── McpPool (manages connections)
//!   │     ├── McpClient ──stdio──▶ MCP Server 1 (e.g., filesystem tools)
//!   │     ├── McpClient ──stdio──▶ MCP Server 2 (e.g., database tools)
//!   │     └── ...
//! ```
//!
//! ## Design Decisions
//!
//! 1. **Stdio transport only** — child process spawning via `TokioChildProcess`.
//!    HTTP/SSE transports can be added later without changing the pool API.
//! 2. **Lazy initialization** — MCP servers are spawned on first tool call,
//!    not at orchestrator startup. This keeps boot time fast.
//! 3. **Tool name routing** — each server's tools are prefixed with its name
//!    to avoid collisions (e.g., `fs_read_file` vs `db_query`).
//! 4. **Failure isolation** — a failed MCP server doesn't crash the orchestrator.
//!    Tool calls fall back to local tools or return an error response.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rmcp::model::{CallToolRequestParams, ContentBlock};
use rmcp::transport::TokioChildProcess;
use rmcp::serve_client;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

/// Configuration for a single MCP server connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// Unique name for this server (used as tool prefix).
    pub name: String,
    /// Command to spawn the MCP server process.
    pub command: PathBuf,
    /// Arguments to pass to the server.
    #[serde(default)]
    pub args: Vec<String>,
    /// Working directory for the server process (optional).
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Timeout for tool calls in seconds (default: 30).
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

fn default_timeout() -> u64 {
    30
}

/// Type alias for the running MCP client service.
type McpClientService = rmcp::service::RunningService<rmcp::RoleClient, ()>;

/// A connected MCP client with its discovered tools.
pub struct McpClient {
    config: McpServerConfig,
    /// The running MCP service (client side).
    service: McpClientService,
    /// Tools available from this server (populated after initialization).
    tools: Vec<rmcp::model::Tool>,
}

impl McpClient {
    /// Connect to an MCP server and discover its tools.
    pub async fn connect(config: McpServerConfig) -> Result<Self, McpError> {
        info!(server = %config.name, "Connecting to MCP server");

        // Build the tokio Command with args and cwd configured
        let mut cmd = tokio::process::Command::new(&config.command);
        for arg in &config.args {
            cmd.arg(arg);
        }
        if let Some(cwd) = &config.cwd {
            cmd.current_dir(cwd);
        }

        // Spawn the child process and create the transport
        let transport = TokioChildProcess::new(cmd)
            .map_err(|e| McpError::SpawnFailed(config.name.clone(), e))?;

        info!(server = %config.name, "Transport established, serving client");

        // Initialize the MCP client service using the default handler ()
        let service = serve_client((), transport)
            .await
            .map_err(|e| McpError::InitFailed(config.name.clone(), e.to_string()))?;

        // Discover available tools via the peer
        let tools = Self::discover_tools(&service).await?;

        info!(server = %config.name, tool_count = tools.len(), "MCP server connected");

        Ok(Self {
            config,
            service,
            tools,
        })
    }

    /// Discover all tools available from this MCP server.
    async fn discover_tools(service: &McpClientService) -> Result<Vec<rmcp::model::Tool>, McpError> {
        let peer = service.peer();
        let list_result = peer
            .list_all_tools()
            .await
            .map_err(|e| McpError::ToolDiscoveryFailed(e.to_string()))?;

        Ok(list_result)
    }

    /// Get the list of tools provided by this server.
    pub fn tools(&self) -> &[rmcp::model::Tool] {
        &self.tools
    }

    /// Call a tool on this MCP server.
    ///
    /// `tool_name` should be the raw tool name (without server prefix).
    /// Returns the text content of the result.
    pub async fn call_tool(
        &mut self,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> Result<String, McpError> {
        let timeout = Duration::from_secs(self.config.timeout_secs);

        // Build params using the constructor (needs 'static, so own the string)
        let mut params = CallToolRequestParams::new(tool_name.to_string());
        if let serde_json::Value::Object(map) = arguments {
            params.arguments = Some(map);
        }

        let result = tokio::time::timeout(
            timeout,
            self.service.peer().call_tool(params),
        )
        .await
        .map_err(|_| McpError::Timeout(self.config.name.clone(), tool_name.to_string()))?
        .map_err(|e| McpError::CallFailed(self.config.name.clone(), tool_name.to_string(), e.to_string()))?;

        // Extract text content from the result
        let text = Self::extract_text_content(&result.content);
        Ok(text)
    }

    /// Extract readable text from MCP content blocks.
    fn extract_text_content(blocks: &[ContentBlock]) -> String {
        blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

}

/// Pool of MCP client connections.
pub struct McpPool {
    clients: HashMap<String, Arc<Mutex<McpClient>>>,
    /// Maps tool name (prefixed) to (server_name, raw_tool_name).
    tool_registry: HashMap<String, (String, String)>,
}

impl Default for McpPool {
    fn default() -> Self {
        Self::new()
    }
}

impl McpPool {
    pub fn new() -> Self {
        Self {
            clients: HashMap::new(),
            tool_registry: HashMap::new(),
        }
    }

    /// Connect to an MCP server and register its tools.
    pub async fn connect(&mut self, config: McpServerConfig) -> Result<(), McpError> {
        let name = config.name.clone();
        if self.clients.contains_key(&name) {
            return Err(McpError::AlreadyConnected(name));
        }

        let client = McpClient::connect(config).await?;
        let tools = client.tools().to_vec();

        // Register tools with server prefix to avoid collisions
        for tool in &tools {
            let prefixed_name = format!("{}_{}", self.sanitize_name(&name), tool.name.to_string());
            self.tool_registry
                .insert(prefixed_name, (name.clone(), tool.name.to_string()));
        }

        self.clients.insert(name.clone(), Arc::new(Mutex::new(client)));
        Ok(())
    }

    /// Disconnect from an MCP server.
    pub fn disconnect(&mut self, name: &str) -> Result<(), McpError> {
        if let Some(_client) = self.clients.remove(name) {
            // The client is dropped here; the RunningService's DropGuard
            // handles cancellation of the underlying process.
            // Remove tools from registry
            self.tool_registry
                .retain(|_, (server, _)| server != name);
            Ok(())
        } else {
            Err(McpError::NotConnected(name.to_string()))
        }
    }

    /// Check if a tool is provided by any connected MCP server.
    pub fn has_tool(&self, prefixed_name: &str) -> bool {
        self.tool_registry.contains_key(prefixed_name)
    }

    /// Find which server provides a given tool.
    pub fn find_server_for_tool(&self, prefixed_name: &str) -> Option<(&str, &str)> {
        self.tool_registry.get(prefixed_name).map(|(s, t)| (s.as_str(), t.as_str()))
    }

    /// List all available MCP tools with their prefixes.
    pub fn list_tools(&self) -> Vec<(String, String)> {
        self.tool_registry
            .iter()
            .map(|(name, (server, raw))| (name.clone(), format!("{} ({})", server, raw)))
            .collect()
    }

    /// Call a tool by its prefixed name.
    ///
    /// Returns the text result from the MCP server.
    pub async fn call_tool(
        &self,
        prefixed_name: &str,
        arguments: serde_json::Value,
    ) -> Result<(String, String), McpError> {
        let (server_name, raw_tool_name) = self
            .tool_registry
            .get(prefixed_name)
            .ok_or_else(|| McpError::ToolNotFound(prefixed_name.to_string()))?
            .clone();

        let client = self
            .clients
            .get(&server_name)
            .ok_or_else(|| McpError::NotConnected(server_name.clone()))?
            .clone();

        let mut client = client.lock().await;
        let result = client.call_tool(&raw_tool_name, arguments).await?;
        Ok((server_name, result))
    }

    /// Disconnect from all servers.
    pub fn disconnect_all(&mut self) {
        let names: Vec<String> = self.clients.keys().cloned().collect();
        for name in names {
            if let Err(e) = self.disconnect(&name) {
                warn!(server = %name, error = %e, "Error disconnecting MCP server");
            }
        }
    }

    /// Get the number of connected servers.
    pub fn len(&self) -> usize {
        self.clients.len()
    }

    /// Check if the pool is empty.
    pub fn is_empty(&self) -> bool {
        self.clients.is_empty()
    }

    fn sanitize_name(&self, name: &str) -> String {
        name.replace(['-', ':', ' '], "_")
    }
}

impl Drop for McpPool {
    fn drop(&mut self) {
        // Note: can't do async cleanup in Drop.
        // Servers will be cleaned up when the process exits.
        debug!(count = self.clients.len(), "Dropping MCP pool");
    }
}

/// Errors that can occur during MCP operations.
#[derive(Debug)]
pub enum McpError {
    /// Failed to spawn the MCP server process.
    SpawnFailed(String, std::io::Error),
    /// Failed to initialize the MCP connection.
    InitFailed(String, String),
    /// Failed to discover tools from the server.
    ToolDiscoveryFailed(String),
    /// Tool call timed out.
    Timeout(String, String),
    /// Tool call failed.
    CallFailed(String, String, String),
    /// Server is already connected.
    AlreadyConnected(String),
    /// Server is not connected.
    NotConnected(String),
    /// Tool not found in registry.
    ToolNotFound(String),
}

impl std::fmt::Display for McpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SpawnFailed(name, e) => write!(f, "Failed to spawn MCP server '{}': {}", name, e),
            Self::InitFailed(name, e) => write!(f, "Failed to init MCP server '{}': {}", name, e),
            Self::ToolDiscoveryFailed(e) => write!(f, "Failed to discover tools: {}", e),
            Self::Timeout(server, tool) => write!(f, "MCP tool call timed out: {} ({})", tool, server),
            Self::CallFailed(server, tool, e) => {
                write!(f, "MCP tool call failed: {} ({}) - {}", tool, server, e)
            }
            Self::AlreadyConnected(name) => write!(f, "MCP server already connected: {}", name),
            Self::NotConnected(name) => write!(f, "MCP server not connected: {}", name),
            Self::ToolNotFound(name) => write!(f, "MCP tool not found: {}", name),
        }
    }
}

impl std::error::Error for McpError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_timeout() {
        assert_eq!(default_timeout(), 30);
    }

    #[test]
    fn test_mcp_pool_empty() {
        let pool = McpPool::new();
        assert!(pool.is_empty());
        assert_eq!(pool.len(), 0);
    }

    #[test]
    fn test_mcp_pool_has_tool() {
        let mut pool = McpPool::new();
        pool.tool_registry.insert("fs_read".to_string(), ("fs".to_string(), "read".to_string()));
        assert!(pool.has_tool("fs_read"));
        assert!(!pool.has_tool("db_query"));
    }

    #[test]
    fn test_mcp_pool_find_server() {
        let mut pool = McpPool::new();
        pool.tool_registry.insert("fs_read".to_string(), ("fs".to_string(), "read".to_string()));
        assert_eq!(pool.find_server_for_tool("fs_read"), Some(("fs", "read")));
        assert_eq!(pool.find_server_for_tool("unknown"), None);
    }

    #[test]
    fn test_mcp_pool_list_tools() {
        let mut pool = McpPool::new();
        pool.tool_registry.insert("fs_read".to_string(), ("fs".to_string(), "read".to_string()));
        pool.tool_registry.insert("db_query".to_string(), ("db".to_string(), "query".to_string()));
        let tools = pool.list_tools();
        assert_eq!(tools.len(), 2);
    }

    #[test]
    fn test_extract_text_content() {
        let blocks = vec![
            ContentBlock::Text(rmcp::model::TextContent::new("Hello".to_string())),
            ContentBlock::Text(rmcp::model::TextContent::new("World".to_string())),
        ];
        let result = McpClient::extract_text_content(&blocks);
        assert_eq!(result, "Hello\nWorld");
    }

    #[test]
    fn test_sanitize_name() {
        let pool = McpPool::new();
        assert_eq!(pool.sanitize_name("my-server"), "my_server");
        assert_eq!(pool.sanitize_name("server:1"), "server_1");
        assert_eq!(pool.sanitize_name("server name"), "server_name");
    }

    #[tokio::test]
    async fn test_mcp_error_display() {
        let err = McpError::ToolNotFound("test_tool".to_string());
        assert!(err.to_string().contains("test_tool"));

        let err = McpError::Timeout("server1".to_string(), "tool1".to_string());
        assert!(err.to_string().contains("timed out"));
    }
}
