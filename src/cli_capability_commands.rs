//! Capability picker CLI subcommands (on-demand skill/tool activation).

use clap::Subcommand;

/// Capability picker subcommands — toggle skills/tools on demand per session.
#[derive(Debug, Subcommand, Clone)]
pub enum CapabilityCommand {
    /// List the capability catalog (skills + tools) with activation state
    List {
        /// Filter by kind: skill or tool
        #[arg(long)]
        kind: Option<String>,
        /// Maximum capabilities to return
        #[arg(short, long, default_value = "200")]
        limit: usize,
        /// Session id (activation scope)
        #[arg(short, long, default_value = "default")]
        session: String,
        /// Override skills directory (default: <cwd>/.agents/skills)
        #[arg(long)]
        skills_dir: Option<String>,
    },
    /// Select capabilities for a task and activate them (TriggerMatcher)
    Pick {
        /// Natural-language task description
        #[arg(long)]
        task: String,
        /// Session id (activation scope)
        #[arg(short, long, default_value = "default")]
        session: String,
        /// Minimum match score (0.0-1.0)
        #[arg(long, default_value = "0.34")]
        threshold: f64,
        /// Propose only; do not commit activations
        #[arg(long, default_value = "false")]
        dry_run: bool,
        /// Override skills directory (default: <cwd>/.agents/skills)
        #[arg(long)]
        skills_dir: Option<String>,
    },
    /// Manually activate a capability for a session
    Activate {
        /// Capability id (e.g. skill:cargo-graph)
        #[arg(short, long)]
        id: String,
        /// Session id (activation scope)
        #[arg(short, long, default_value = "default")]
        session: String,
    },
    /// Manually deactivate a capability for a session
    Deactivate {
        /// Capability id (e.g. skill:cargo-graph)
        #[arg(short, long)]
        id: String,
        /// Session id (activation scope)
        #[arg(short, long, default_value = "default")]
        session: String,
    },
    /// List capabilities active in a session
    Active {
        /// Session id (activation scope)
        #[arg(short, long, default_value = "default")]
        session: String,
    },
}
