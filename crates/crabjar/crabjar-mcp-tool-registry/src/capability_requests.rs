//! Request payloads for the capability picker MCP tools.
//!
//! Split out of `capability_tools` to keep that module under the 500-LoC gate
//! as the tool surface grows (AGENTS.md: types live in their own file).
//! Re-exported from `capability_tools`, so existing paths keep working.

use rmcp::schemars;

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct CapabilitySearchRequest {
    /// Natural-language task description
    pub task: String,
    /// Session id (activation scope); defaults to "default"
    pub session: Option<String>,
    /// Minimum match score 0.0-1.0; defaults to 0.34
    pub threshold: Option<f64>,
    /// Override skills directory (default `<cwd>/.agents/skills`)
    pub skills_dir: Option<String>,
    /// Escalate weak matches through the in-process rules brain (default true)
    pub escalate: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct CapabilitySelectRequest {
    /// Natural-language task description
    pub task: String,
    /// Session id (activation scope); defaults to "default"
    pub session: Option<String>,
    /// Minimum match score 0.0-1.0; defaults to 0.34
    pub threshold: Option<f64>,
    /// Override skills directory (default `<cwd>/.agents/skills`)
    pub skills_dir: Option<String>,
    /// Escalate weak matches through the in-process rules brain (default true)
    pub escalate: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct CapabilityActivateRequest {
    /// Capability id (e.g. `skill:cargo-graph`)
    pub id: String,
    /// Session id; defaults to "default"
    pub session: Option<String>,
    /// true = activate, false = deactivate
    pub active: bool,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct CapabilityListActiveRequest {
    /// Session id; defaults to "default"
    pub session: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct CapabilityListRequest {
    /// Filter by kind: "skill" or "tool"
    pub kind: Option<String>,
    /// Maximum capabilities to return (default 200)
    pub limit: Option<usize>,
    /// Session id; defaults to "default"
    pub session: Option<String>,
    /// Override skills directory (default `<cwd>/.agents/skills`)
    pub skills_dir: Option<String>,
}
