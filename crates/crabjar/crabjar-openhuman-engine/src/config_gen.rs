//! Generate OpenHuman configuration from CrabJar settings.
//!
//! Creates the `config.toml` that OpenHuman reads on startup, mapping
//! CrabJar's execution parameters to OpenHuman's configuration schema.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tracing::{info, instrument};

use crate::error::EngineError;

/// Configuration for generating OpenHuman config.toml.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenHumanConfig {
    /// Provider endpoint URL (e.g., "http://localhost:34005/v1").
    pub provider_endpoint: String,

    /// Provider API key.
    pub provider_api_key: String,

    /// Model ID to use.
    pub model_id: String,

    /// Maximum tool iterations per turn.
    pub max_tool_iterations: u32,

    /// Enable parallel tool execution.
    pub parallel_tools: bool,

    /// Tool result budget in bytes.
    pub tool_result_budget_bytes: usize,

    /// Enable TokenJuice compression.
    pub enable_tokenjuice: bool,

    /// Minimum characters before TokenJuice activates.
    pub tokenjuice_min_chars: usize,

    /// Maximum compression ratio (0.1 = 90% reduction).
    pub tokenjuice_max_ratio: f64,

    /// Allowed commands for the agent to execute.
    pub allowed_commands: Vec<String>,
}

impl Default for OpenHumanConfig {
    fn default() -> Self {
        Self {
            provider_endpoint: "http://localhost:34005/v1".into(),
            provider_api_key: String::new(),
            model_id:
                "DavidAU/Qwen3.8-27B-Ultimate-Heretic-Uncensored-Turbo-Brilliance-50x-AGI-NEO-GGUF"
                    .into(),
            max_tool_iterations: 10,
            parallel_tools: false,
            tool_result_budget_bytes: 16384,
            enable_tokenjuice: true,
            tokenjuice_min_chars: 500,
            tokenjuice_max_ratio: 0.1,
            allowed_commands: vec![
                "ls".into(),
                "cat".into(),
                "grep".into(),
                "find".into(),
                "head".into(),
                "tail".into(),
                "wc".into(),
                "du".into(),
                "df".into(),
                "ps".into(),
                "whoami".into(),
                "pwd".into(),
                "date".into(),
                "echo".into(),
                "mkdir".into(),
                "touch".into(),
                "cp".into(),
                "mv".into(),
                "rm".into(),
                "git".into(),
            ],
        }
    }
}

impl OpenHumanConfig {
    /// Generate the config.toml content.
    pub fn to_toml(&self) -> String {
        let mut allowed_cmds = String::new();
        for cmd in &self.allowed_commands {
            allowed_cmds.push_str(&format!("  \"{}\",\n", cmd));
        }

        format!(
            "[agent]\n             max_tool_iterations = {}\n             parallel_tools = {}\n             tool_result_budget_bytes = {}\n\n             [agent.tool_search]\n             enabled = true\n             ranker = \"jev\"\n             top_k = 3\n             max_limit = 20\n             promote_found_tools = true\n\n             [tokenjuice]\n             enabled = {}\n             min_input_chars = {}\n             max_compressed_ratio = {}\n\n             [autonomy]\n             allowed_commands = [\n             {}\n             ]\n             allow_tool_install = true\n",
            self.max_tool_iterations,
            self.parallel_tools,
            self.tool_result_budget_bytes,
            self.enable_tokenjuice,
            self.tokenjuice_min_chars,
            self.tokenjuice_max_ratio,
            allowed_cmds.trim_end_matches(",\n"),
        )
    }

    /// Write the config.toml to the specified directory.
    #[instrument(skip_all)]
    pub fn write_to(&self, dir: &PathBuf) -> Result<PathBuf, EngineError> {
        std::fs::create_dir_all(dir)
            .map_err(|e| EngineError::Config(format!("Failed to create config dir: {}", e)))?;

        let path = dir.join("config.toml");
        let content = self.to_toml();

        std::fs::write(&path, &content)
            .map_err(|e| EngineError::Config(format!("Failed to write config.toml: {}", e)))?;

        info!(path = %path.display(), "Wrote OpenHuman config.toml");
        Ok(path)
    }
}
