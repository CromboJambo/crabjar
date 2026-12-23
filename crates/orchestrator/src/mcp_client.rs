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
use rmcp::serve_client;
use rmcp::transport::TokioChildProcess;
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
    async fn discover_tools(
        service: &McpClientService,
    ) -> Result<Vec<rmcp::model::Tool>, McpError> {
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
    /// Validates arguments against the tool's input schema before sending.
    /// `arguments` must be a JSON object of named parameters — positional
    /// typestate args must be converted first via [`McpPool::call_tool_positional`]
    /// (spec 5.3). Non-object arguments are rejected, not silently dropped.
    /// Returns the text content of the result.
    pub async fn call_tool(
        &mut self,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> Result<String, McpError> {
        let timeout = Duration::from_secs(self.config.timeout_secs);

        // Validate args against the tool's input schema if we have it cached
        if let Some(tool) = self.tools.iter().find(|t| t.name.as_ref() == tool_name) {
            validate_args_against_schema(tool_name, &arguments, &tool.input_schema)?;
        }

        // Build params using the constructor (needs 'static, so own the string).
        // MCP `arguments` is a JSON object; anything else cannot be sent. Fail
        // loudly instead of silently dropping — the old behavior invoked tools
        // with zero arguments when callers passed arrays.
        let mut params = CallToolRequestParams::new(tool_name.to_string());
        match arguments {
            serde_json::Value::Object(map) => params.arguments = Some(map),
            other => {
                return Err(McpError::ArgumentConversionFailed {
                    tool: tool_name.to_string(),
                    reason: format!(
                        "expected a JSON object of named arguments, got {}; \
                         positional args must be converted via call_tool_positional",
                        json_type_name(&other)
                    ),
                });
            }
        }

        let result = tokio::time::timeout(timeout, self.service.peer().call_tool(params))
            .await
            .map_err(|_| McpError::Timeout(self.config.name.clone(), tool_name.to_string()))?
            .map_err(|e| {
                McpError::CallFailed(
                    self.config.name.clone(),
                    tool_name.to_string(),
                    e.to_string(),
                )
            })?;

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
            let prefixed_name = format!("{}_{}", self.sanitize_name(&name), tool.name);
            self.tool_registry
                .insert(prefixed_name, (name.clone(), tool.name.to_string()));
        }

        self.clients
            .insert(name.clone(), Arc::new(Mutex::new(client)));
        Ok(())
    }

    /// Disconnect from an MCP server.
    #[allow(dead_code)] // WIP MCP client surface
    pub fn disconnect(&mut self, name: &str) -> Result<(), McpError> {
        if let Some(_client) = self.clients.remove(name) {
            // The client is dropped here; the RunningService's DropGuard
            // handles cancellation of the underlying process.
            // Remove tools from registry
            self.tool_registry.retain(|_, (server, _)| server != name);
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
    #[allow(dead_code)] // WIP MCP client surface
    pub fn find_server_for_tool(&self, prefixed_name: &str) -> Option<(&str, &str)> {
        self.tool_registry
            .get(prefixed_name)
            .map(|(s, t)| (s.as_str(), t.as_str()))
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
    /// If the tool is not found, includes fuzzy suggestions in the error.
    #[allow(dead_code)] // WIP MCP client surface
    pub async fn call_tool(
        &self,
        prefixed_name: &str,
        arguments: serde_json::Value,
    ) -> Result<(String, String), McpError> {
        let (server_name, raw_tool_name) = match self.tool_registry.get(prefixed_name) {
            Some(entry) => entry.clone(),
            None => {
                // Provide fuzzy suggestions for the closest matching tools
                let available: Vec<String> = self.tool_registry.keys().cloned().collect();
                let suggestions = fuzzy_match_tool(prefixed_name, &available, 3);
                return Err(McpError::ToolNotFound {
                    name: prefixed_name.to_string(),
                    suggestions,
                });
            }
        };

        let client = self
            .clients
            .get(&server_name)
            .ok_or_else(|| McpError::NotConnected(server_name.clone()))?
            .clone();

        let mut client = client.lock().await;
        let result = client.call_tool(&raw_tool_name, arguments).await?;
        Ok((server_name, result))
    }

    /// Call a tool by prefixed name, converting positional typestate args
    /// (`Vec<String>`) into named JSON arguments using the tool's cached input
    /// schema (spec 5.3). This is the dispatch entry point for
    /// `execute_tool_call`; [`McpPool::call_tool`] remains the low-level
    /// object-args API.
    pub async fn call_tool_positional(
        &self,
        prefixed_name: &str,
        args: &[String],
    ) -> Result<(String, String), McpError> {
        let (server_name, raw_tool_name) = match self.tool_registry.get(prefixed_name) {
            Some(entry) => entry.clone(),
            None => {
                // Provide fuzzy suggestions for the closest matching tools
                let available: Vec<String> = self.tool_registry.keys().cloned().collect();
                let suggestions = fuzzy_match_tool(prefixed_name, &available, 3);
                return Err(McpError::ToolNotFound {
                    name: prefixed_name.to_string(),
                    suggestions,
                });
            }
        };

        let client = self
            .clients
            .get(&server_name)
            .ok_or_else(|| McpError::NotConnected(server_name.clone()))?
            .clone();

        let mut client = client.lock().await;

        // Build named arguments from the cached schema (spec 5.3). A missing
        // schema is only tolerable for zero-arg calls — never silently drop
        // arguments when no schema is available.
        let arguments = match client
            .tools()
            .iter()
            .find(|t| t.name.as_ref() == raw_tool_name)
        {
            Some(tool) => positional_args_to_object(prefixed_name, args, &tool.input_schema)?,
            None if args.is_empty() => serde_json::Value::Object(serde_json::Map::new()),
            None => {
                return Err(McpError::ArgumentConversionFailed {
                    tool: prefixed_name.to_string(),
                    reason: format!(
                        "no cached input schema for '{}' on server '{}'; \
                         cannot map {} positional arg(s)",
                        raw_tool_name,
                        server_name,
                        args.len()
                    ),
                });
            }
        };

        let result = client.call_tool(&raw_tool_name, arguments).await?;
        Ok((server_name, result))
    }

    /// Disconnect from all servers.
    #[allow(dead_code)] // WIP MCP client surface
    pub fn disconnect_all(&mut self) {
        let names: Vec<String> = self.clients.keys().cloned().collect();
        for name in names {
            if let Err(e) = self.disconnect(&name) {
                warn!(server = %name, error = %e, "Error disconnecting MCP server");
            }
        }
    }

    /// Get the number of connected servers.
    #[allow(dead_code)] // WIP MCP client surface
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
    /// Tool not found in registry (includes fuzzy suggestions).
    ToolNotFound {
        name: String,
        suggestions: Vec<String>,
    },
    /// Arguments failed schema validation before tool call.
    SchemaValidationFailed { tool: String, errors: Vec<String> },
    /// Positional args could not be mapped onto the tool's schema parameters.
    ArgumentConversionFailed { tool: String, reason: String },
}

impl std::fmt::Display for McpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SpawnFailed(name, e) => write!(f, "Failed to spawn MCP server '{}': {}", name, e),
            Self::InitFailed(name, e) => write!(f, "Failed to init MCP server '{}': {}", name, e),
            Self::ToolDiscoveryFailed(e) => write!(f, "Failed to discover tools: {}", e),
            Self::Timeout(server, tool) => {
                write!(f, "MCP tool call timed out: {} ({})", tool, server)
            }
            Self::CallFailed(server, tool, e) => {
                write!(f, "MCP tool call failed: {} ({}) - {}", tool, server, e)
            }
            Self::AlreadyConnected(name) => write!(f, "MCP server already connected: {}", name),
            Self::NotConnected(name) => write!(f, "MCP server not connected: {}", name),
            Self::ToolNotFound { name, suggestions } => {
                if suggestions.is_empty() {
                    write!(f, "MCP tool not found: {}", name)
                } else {
                    write!(
                        f,
                        "MCP tool not found: {}. Did you mean: {}?",
                        name,
                        suggestions.join(", ")
                    )
                }
            }
            Self::SchemaValidationFailed { tool, errors } => {
                write!(
                    f,
                    "Schema validation failed for '{}': {}",
                    tool,
                    errors.join("; ")
                )
            }
            Self::ArgumentConversionFailed { tool, reason } => {
                write!(f, "Cannot convert args for MCP tool '{}': {}", tool, reason)
            }
        }
    }
}

impl std::error::Error for McpError {}

/// Compute Levenshtein distance between two strings.
fn levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let (m, n) = (a_chars.len(), b_chars.len());
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }

    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr: Vec<usize> = vec![0; n + 1];

    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = if a_chars[i - 1] == b_chars[j - 1] {
                0
            } else {
                1
            };
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[n]
}

/// Find the closest matching tool names using Levenshtein distance.
/// Returns up to `max_suggestions` tools within a reasonable edit distance.
pub fn fuzzy_match_tool(
    query: &str,
    available_tools: &[String],
    max_suggestions: usize,
) -> Vec<String> {
    if query.is_empty() || available_tools.is_empty() {
        return Vec::new();
    }

    let threshold = (query.len() / 2).max(2); // Allow up to half the length as edits, min 2

    let mut scored: Vec<(usize, &String)> = available_tools
        .iter()
        .map(|tool| {
            let dist = levenshtein(query.to_lowercase().as_str(), tool.to_lowercase().as_str());
            (dist, tool)
        })
        .filter(|(dist, _)| *dist <= threshold)
        .collect();

    scored.sort_by_key(|(dist, _)| *dist);
    scored
        .into_iter()
        .take(max_suggestions)
        .map(|(_, tool)| tool.clone())
        .collect()
}

/// Validate arguments against a tool's JSON Schema input_schema.
/// Performs lightweight validation: checks required fields are present and
/// top-level types match (object, string, number, boolean, array).
/// Returns Ok(()) if valid, or Err with a list of validation errors.
pub fn validate_args_against_schema(
    tool_name: &str,
    arguments: &serde_json::Value,
    input_schema: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), McpError> {
    let mut errors = Vec::new();

    // Check if arguments is an object when schema expects one
    let args_obj = match arguments {
        serde_json::Value::Object(map) => map,
        _ => return Ok(()), // Non-object args; be lenient
    };

    // Check required fields
    if let Some(required) = input_schema.get("required")
        && let Some(required_arr) = required.as_array()
    {
        for req_val in required_arr {
            if let Some(req_field) = req_val.as_str()
                && !args_obj.contains_key(req_field)
            {
                errors.push(format!("missing required field '{}'", req_field));
            }
        }
    }

    // Check types of provided fields against schema properties
    if let Some(properties) = input_schema.get("properties").and_then(|v| v.as_object()) {
        for (field_name, field_value) in args_obj.iter() {
            if let Some(prop_schema) = properties.get(field_name)
                && let Some(expected_type) = prop_schema.get("type").and_then(|t| t.as_str())
            {
                let actual_type_ok = match expected_type {
                    "string" => field_value.is_string(),
                    "number" | "integer" => field_value.is_number(),
                    "boolean" => field_value.is_boolean(),
                    "array" => field_value.is_array(),
                    "object" => field_value.is_object(),
                    _ => true, // Unknown type in schema; skip validation
                };
                if !actual_type_ok {
                    errors.push(format!(
                        "field '{}' expected type '{}', got {}",
                        field_name,
                        expected_type,
                        json_type_name(field_value)
                    ));
                }
            }
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(McpError::SchemaValidationFailed {
            tool: tool_name.to_string(),
            errors,
        })
    }
}

fn json_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Convert positional typestate args (`Vec<String>`) into a named JSON object
/// using a tool's input schema (spec 5.3).
///
/// Parameter order is deterministic: required fields first (in the order the
/// schema lists them), then remaining properties alphabetically. serde_json
/// maps are BTreeMaps in this workspace (no `preserve_order` feature), so the
/// alphabetical fallback is stable across runs.
///
/// Values are coerced to the schema-declared type when unambiguous
/// (integer/number/boolean); anything else stays a string. Fewer args than
/// parameters is allowed — missing params are omitted so schema validation in
/// `McpClient::call_tool` reports them if required. More args than parameters
/// is an error rather than silently dropped data.
pub fn positional_args_to_object(
    tool_name: &str,
    args: &[String],
    input_schema: &serde_json::Map<String, serde_json::Value>,
) -> Result<serde_json::Value, McpError> {
    let properties = match input_schema.get("properties").and_then(|v| v.as_object()) {
        Some(p) if !p.is_empty() => p,
        _ => {
            // No declared parameters: only zero-arg calls are convertible.
            if args.is_empty() {
                return Ok(serde_json::Value::Object(serde_json::Map::new()));
            }
            return Err(McpError::ArgumentConversionFailed {
                tool: tool_name.to_string(),
                reason: format!(
                    "tool schema declares no parameters but {} positional arg(s) were given",
                    args.len()
                ),
            });
        }
    };

    // Deterministic parameter order: required first (declared order), then
    // remaining properties alphabetically.
    let mut param_names: Vec<&str> = Vec::new();
    if let Some(required) = input_schema.get("required").and_then(|v| v.as_array()) {
        for req in required.iter().filter_map(|v| v.as_str()) {
            if properties.contains_key(req) && !param_names.contains(&req) {
                param_names.push(req);
            }
        }
    }
    let mut alphabetical: Vec<&str> = properties.keys().map(String::as_str).collect();
    alphabetical.sort_unstable();
    for name in alphabetical {
        if !param_names.contains(&name) {
            param_names.push(name);
        }
    }

    if args.len() > param_names.len() {
        return Err(McpError::ArgumentConversionFailed {
            tool: tool_name.to_string(),
            reason: format!(
                "{} positional args but schema declares {} parameter(s): [{}]",
                args.len(),
                param_names.len(),
                param_names.join(", ")
            ),
        });
    }

    let mut map = serde_json::Map::new();
    for (i, arg) in args.iter().enumerate() {
        let name = param_names[i];
        map.insert(
            name.to_string(),
            coerce_arg_to_schema_type(arg, properties.get(name)),
        );
    }
    Ok(serde_json::Value::Object(map))
}

/// Coerce a positional string arg to the type declared by its schema property.
/// Unparseable values fall back to strings rather than failing the call —
/// `validate_args_against_schema` catches genuine type mismatches downstream.
fn coerce_arg_to_schema_type(
    raw: &str,
    prop_schema: Option<&serde_json::Value>,
) -> serde_json::Value {
    let ty = prop_schema
        .and_then(|s| s.get("type"))
        .and_then(|t| t.as_str())
        .unwrap_or("string");
    match ty {
        "integer" => raw
            .parse::<i64>()
            .map(serde_json::Value::from)
            .unwrap_or_else(|_| serde_json::Value::String(raw.to_string())),
        "number" => raw
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(serde_json::Value::Number)
            .unwrap_or_else(|| serde_json::Value::String(raw.to_string())),
        "boolean" => match raw {
            "true" => serde_json::Value::Bool(true),
            "false" => serde_json::Value::Bool(false),
            _ => serde_json::Value::String(raw.to_string()),
        },
        // "string", "array", "object", or unknown type → keep the raw string.
        _ => serde_json::Value::String(raw.to_string()),
    }
}

/// Background discovery daemon that periodically refreshes tool lists from connected MCP servers.
/// Optionally syncs discovered tools to a ToolRegistry database.
#[derive(Clone)]
pub struct McpDiscoveryDaemon {
    /// Interval between discovery polls.
    #[allow(dead_code)] // WIP: daemon not yet started
    interval: Duration,
    /// Handle to cancel the background task (shared via Arc for Clone).
    cancel_handle: Option<Arc<tokio::sync::watch::Sender<bool>>>,
}

impl McpDiscoveryDaemon {
    /// Start a discovery daemon that polls the given pool for tool changes.
    ///
    /// The daemon spawns a background tokio task that every `interval`:
    /// 1. Re-queries each connected MCP server for its current tool list
    /// 2. Diffs against the pool's cached registry
    /// 3. Updates the pool with new/removed tools
    /// 4. Syncs changes to the ToolRegistry DB if provided (marked source="mcp")
    pub fn start(
        pool: Arc<Mutex<McpPool>>,
        interval: Duration,
        registry_path: Option<PathBuf>,
    ) -> Self {
        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);

        tokio::spawn(async move {
            loop {
                // Wait for either the interval to elapse or cancellation
                let should_stop = tokio::select! {
                    _ = tokio::time::sleep(interval) => false,
                    _ = cancel_rx.changed() => *cancel_rx.borrow(),
                };

                if should_stop {
                    info!("MCP discovery daemon stopped");
                    break;
                }

                // Perform discovery round
                let mut pool_guard = pool.lock().await;
                let servers: Vec<String> = pool_guard.clients.keys().cloned().collect();

                for server_name in servers {
                    if let Some(client_arc) = pool_guard.clients.get(&server_name).cloned() {
                        match Self::refresh_server_tools(&mut pool_guard, &server_name, client_arc)
                            .await
                        {
                            Ok((added, removed)) => {
                                if !added.is_empty() || !removed.is_empty() {
                                    info!(
                                        server = %server_name,
                                        added = ?added,
                                        removed = ?removed,
                                        "MCP tool list changed"
                                    );

                                    // Sync changes to ToolRegistry DB if configured
                                    if let Some(ref reg_path) = registry_path {
                                        Self::sync_registry_changes(reg_path, &added, &removed);
                                    }
                                }
                            }
                            Err(e) => {
                                warn!(server = %server_name, error = %e, "Failed to refresh MCP tools");
                            }
                        }
                    }
                }
            }
        });

        Self {
            interval,
            cancel_handle: Some(Arc::new(cancel_tx)),
        }
    }

    /// Sync tool additions/removals to the ToolRegistry database.
    fn sync_registry_changes(registry_path: &PathBuf, added: &[String], removed: &[String]) {
        if let Ok(conn) = rusqlite::Connection::open(registry_path) {
            let registry = crabjar_tool_registry::ToolRegistry::new(&conn);
            if registry.init().is_err() {
                return;
            }

            // Unregister removed tools
            for tool_name in removed {
                if let Err(e) = registry.unregister_tool(tool_name) {
                    warn!(tool = %tool_name, error = %e, "Failed to unregister MCP tool from registry");
                }
            }

            // Register added tools (marked as source="mcp")
            for tool_name in added {
                let metadata = serde_json::json!({
                    "source": "mcp",
                    "discovered_at": chrono::Utc::now().to_rfc3339()
                })
                .to_string();

                if let Err(e) = registry.register_tool(
                    tool_name,
                    "mcp",
                    &format!("MCP tool: {}", tool_name),
                    "{}", // Schema populated at call time from MCP server
                    "auto",
                    1,   // Trust layer 1 (external)
                    0.8, // Moderate confidence for auto-discovered tools
                    &metadata,
                ) {
                    warn!(tool = %tool_name, error = %e, "Failed to register MCP tool in registry");
                }
            }
        } else {
            debug!(
                "ToolRegistry DB not available at {:?}; skipping sync",
                registry_path
            );
        }
    }

    /// Refresh tool list for a single server and update the pool registry.
    async fn refresh_server_tools(
        pool: &mut McpPool,
        server_name: &str,
        client_arc: Arc<Mutex<McpClient>>,
    ) -> Result<(Vec<String>, Vec<String>), McpError> {
        let mut client = client_arc.lock().await;

        // Re-discover tools from the server
        let new_tools = Self::discover_tools_from_client(&client).await?;
        let new_tool_names: Vec<String> = new_tools.iter().map(|t| t.name.to_string()).collect();

        // Compute diff against current registry for this server
        let sanitized_server = pool.sanitize_name(server_name);
        let current_prefixed: Vec<String> = pool
            .tool_registry
            .iter()
            .filter(|(_, (s, _))| s == server_name)
            .map(|(name, _)| name.clone())
            .collect();

        let new_prefixed: Vec<String> = new_tool_names
            .iter()
            .map(|t| format!("{}_{}", sanitized_server, t))
            .collect();

        let added: Vec<String> = new_prefixed
            .iter()
            .filter(|n| !current_prefixed.contains(n))
            .cloned()
            .collect();
        let removed: Vec<String> = current_prefixed
            .iter()
            .filter(|n| !new_prefixed.contains(n))
            .cloned()
            .collect();

        if added.is_empty() && removed.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }

        // Update registry: remove stale entries, add new ones
        pool.tool_registry.retain(|_, (s, _)| s != server_name);
        for tool in &new_tools {
            let prefixed_name = format!("{}_{}", sanitized_server, tool.name);
            pool.tool_registry.insert(
                prefixed_name,
                (server_name.to_string(), tool.name.to_string()),
            );
        }

        // Update the client's cached tools
        client.tools = new_tools;

        Ok((added, removed))
    }

    /// Discover tools from a connected client.
    async fn discover_tools_from_client(
        client: &McpClient,
    ) -> Result<Vec<rmcp::model::Tool>, McpError> {
        let peer = client.service.peer();
        let list_result = peer
            .list_all_tools()
            .await
            .map_err(|e| McpError::ToolDiscoveryFailed(e.to_string()))?;
        Ok(list_result)
    }

    /// Stop the discovery daemon.
    pub fn stop(&mut self) {
        if let Some(tx) = &self.cancel_handle {
            let _ = tx.send(true);
        }
    }
}

impl Drop for McpDiscoveryDaemon {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        pool.tool_registry.insert(
            "fs_read".to_string(),
            ("fs".to_string(), "read".to_string()),
        );
        assert!(pool.has_tool("fs_read"));
        assert!(!pool.has_tool("db_query"));
    }

    #[test]
    fn test_mcp_pool_find_server() {
        let mut pool = McpPool::new();
        pool.tool_registry.insert(
            "fs_read".to_string(),
            ("fs".to_string(), "read".to_string()),
        );
        assert_eq!(pool.find_server_for_tool("fs_read"), Some(("fs", "read")));
        assert_eq!(pool.find_server_for_tool("unknown"), None);
    }

    #[test]
    fn test_mcp_pool_list_tools() {
        let mut pool = McpPool::new();
        pool.tool_registry.insert(
            "fs_read".to_string(),
            ("fs".to_string(), "read".to_string()),
        );
        pool.tool_registry.insert(
            "db_query".to_string(),
            ("db".to_string(), "query".to_string()),
        );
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
        let err = McpError::ToolNotFound {
            name: "test_tool".to_string(),
            suggestions: vec!["test_tools".to_string()],
        };
        assert!(err.to_string().contains("test_tool"));

        let err = McpError::Timeout("server1".to_string(), "tool1".to_string());
        assert!(err.to_string().contains("timed out"));
    }

    #[test]
    fn test_levenshtein_distance() {
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(levenshtein("", "abc"), 3);
        assert_eq!(levenshtein("abc", ""), 3);
        assert_eq!(levenshtein("same", "same"), 0);
    }

    #[test]
    fn test_fuzzy_match_tool() {
        let tools = vec![
            "fs_read".to_string(),
            "fs_write".to_string(),
            "db_query".to_string(),
            "db_insert".to_string(),
        ];

        // Close match
        let suggestions = fuzzy_match_tool("fs_readd", &tools, 3);
        assert!(suggestions.contains(&"fs_read".to_string()));

        // No close match
        let suggestions = fuzzy_match_tool("xyz_nonexistent", &tools, 3);
        assert!(suggestions.is_empty());

        // Multiple matches sorted by distance
        let suggestions = fuzzy_match_tool("db_qry", &tools, 3);
        assert!(suggestions.contains(&"db_query".to_string()));
    }

    #[test]
    fn test_validate_args_against_schema() {
        use serde_json::json;

        let schema = json!({
            "type": "object",
            "required": ["path"],
            "properties": {
                "path": {"type": "string"},
                "encoding": {"type": "string"}
            }
        })
        .as_object()
        .unwrap()
        .clone();

        // Valid args
        let valid = json!({"path": "/tmp/test.txt", "encoding": "utf-8"});
        assert!(validate_args_against_schema("test_tool", &valid, &schema).is_ok());

        // Missing required field
        let missing_required = json!({"encoding": "utf-8"});
        let result = validate_args_against_schema("test_tool", &missing_required, &schema);
        assert!(result.is_err());
        match result {
            Err(McpError::SchemaValidationFailed { errors, .. }) => {
                assert!(
                    errors
                        .iter()
                        .any(|e| e.contains("missing required field 'path'"))
                );
            }
            _ => panic!("Expected SchemaValidationFailed"),
        }

        // Wrong type
        let wrong_type = json!({"path": 123});
        let result = validate_args_against_schema("test_tool", &wrong_type, &schema);
        assert!(result.is_err());
        match result {
            Err(McpError::SchemaValidationFailed { errors, .. }) => {
                assert!(errors.iter().any(|e| e.contains("expected type 'string'")));
            }
            _ => panic!("Expected SchemaValidationFailed"),
        }
    }

    #[test]
    fn positional_args_map_required_first_then_alphabetical() {
        let schema = json!({
            "type": "object",
            "properties": {
                "zebra": {"type": "string"},
                "alpha": {"type": "string"},
                "middle": {"type": "integer"}
            },
            "required": ["middle"]
        });
        let args = vec!["7".to_string(), "second".to_string(), "third".to_string()];
        let result = positional_args_to_object("t", &args, schema.as_object().unwrap()).unwrap();
        // required first (middle), then alphabetical (alpha, zebra)
        assert_eq!(result["middle"], json!(7));
        assert_eq!(result["alpha"], json!("second"));
        assert_eq!(result["zebra"], json!("third"));
    }

    #[test]
    fn positional_args_coerce_schema_types() {
        let schema = json!({
            "type": "object",
            "properties": {
                "count": {"type": "integer"},
                "ratio": {"type": "number"},
                "flag": {"type": "boolean"},
                "name": {"type": "string"}
            },
            "required": ["count", "ratio", "flag", "name"]
        });
        let args = vec![
            "42".to_string(),
            "3.5".to_string(),
            "true".to_string(),
            "hello".to_string(),
        ];
        let result = positional_args_to_object("t", &args, schema.as_object().unwrap()).unwrap();
        assert_eq!(result["count"], json!(42));
        assert_eq!(result["ratio"], json!(3.5));
        assert_eq!(result["flag"], json!(true));
        assert_eq!(result["name"], json!("hello"));
    }

    #[test]
    fn positional_args_unparseable_falls_back_to_string() {
        let schema = json!({
            "type": "object",
            "properties": {"count": {"type": "integer"}}
        });
        let args = vec!["not-a-number".to_string()];
        let result = positional_args_to_object("t", &args, schema.as_object().unwrap()).unwrap();
        assert_eq!(result["count"], json!("not-a-number"));
    }

    #[test]
    fn positional_args_too_many_errors() {
        let schema = json!({
            "type": "object",
            "properties": {"only": {"type": "string"}}
        });
        let args = vec!["a".to_string(), "b".to_string()];
        let err = positional_args_to_object("t", &args, schema.as_object().unwrap()).unwrap_err();
        assert!(matches!(err, McpError::ArgumentConversionFailed { .. }));
    }

    #[test]
    fn positional_args_fewer_than_params_omits_missing() {
        let schema = json!({
            "type": "object",
            "properties": {"a": {"type": "string"}, "b": {"type": "string"}},
            "required": ["a", "b"]
        });
        let args = vec!["only-a".to_string()];
        let result = positional_args_to_object("t", &args, schema.as_object().unwrap()).unwrap();
        assert_eq!(result["a"], json!("only-a"));
        assert!(result.get("b").is_none());
        // Schema validation downstream must catch the missing required param.
        let validation = validate_args_against_schema("t", &result, schema.as_object().unwrap());
        assert!(validation.is_err());
    }

    #[test]
    fn positional_args_no_params_rejects_nonempty_args() {
        let schema = json!({"type": "object"});
        let args = vec!["stray".to_string()];
        let err = positional_args_to_object("t", &args, schema.as_object().unwrap()).unwrap_err();
        assert!(matches!(err, McpError::ArgumentConversionFailed { .. }));

        let empty: Vec<String> = vec![];
        let ok = positional_args_to_object("t", &empty, schema.as_object().unwrap()).unwrap();
        assert_eq!(ok, json!({}));
    }
}
