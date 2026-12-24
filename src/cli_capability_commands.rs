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
    /// Select capabilities for a task and activate them (matcher-first; weak matches escalate through the in-process rules brain)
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
        /// Disable escalation through the in-process rules brain
        #[arg(long)]
        no_escalate: bool,
        /// Override skills directory (default: <cwd>/.agents/skills)
        #[arg(long)]
        skills_dir: Option<String>,
    },
    /// Manage the always-on core capability set (spec §10.2)
    Core {
        #[command(subcommand)]
        action: CoreAction,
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
    /// Analyze captured usage events — per-capability counts, rule
    /// effectiveness, and zero-usage trim candidates (flywheel measurement)
    Stats {
        /// Only include events from the last N days (default: all time)
        #[arg(long)]
        since: Option<u32>,
        /// Restrict to a single session id (default: all sessions)
        #[arg(short, long)]
        session: Option<String>,
        /// Override skills directory (catalog projection for zero-usage report)
        #[arg(long)]
        skills_dir: Option<String>,
    },
}

/// `capability core` subcommands — manage the always-on core set.
///
/// Core members are active in every session regardless of selection; the
/// picker rejects their explicit deactivation. Membership persists to the
/// project's activation DB and takes effect for subsequent invocations.
#[derive(Debug, Subcommand, Clone)]
pub enum CoreAction {
    /// List core capability ids
    List,
    /// Add a capability to the core set (validates against the catalog)
    Add {
        /// Capability id (e.g. skill:cargo-graph)
        id: String,
    },
    /// Remove a capability from the core set
    Remove {
        /// Capability id (e.g. skill:cargo-graph)
        id: String,
    },
}
