#![allow(dead_code)]

use clap::{CommandFactory, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "crabjar",
    about = "CLI for local state-docs management",
    disable_help_flag = true,
    disable_help_subcommand = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<CliCommand>,
}

#[derive(Debug, Subcommand, Clone)]
pub enum CliCommand {
    /// Show help as structured JSON
    Help,

    /// Manage state-docs
    State {
        #[command(subcommand)]
        command: StateCommand,
    },

    /// Manage knowledge store
    Knowledge {
        #[command(subcommand)]
        command: KnowledgeCommand,
    },

    /// Manage dotfile promotions
    Dotfile {
        #[command(subcommand)]
        command: DotfileCommand,
    },

    /// Show workspace configuration
    Workspace {
        #[command(subcommand)]
        command: WorkspaceCommand,
    },

    /// Guard: pending queue management and provenance verification
    Guard {
        #[command(subcommand)]
        command: GuardCommand,
    },

    /// Execute command with guard + telemetry
    Exec {
        #[arg(long)]
        command: String,

        #[arg(short, long)]
        args: Vec<String>,

        #[arg(short = 'C', long, default_value = "")]
        cwd: String,

        #[arg(short, long)]
        reason: String,

        #[arg(short, long, default_value = "false")]
        dry_run: bool,

        /// Run command in isolated Podman container (rootless)
        #[arg(long, default_value = "false")]
        container: bool,

        /// Execute on remote machine via SSH bastion
        #[arg(long)]
        target: Option<String>,

        /// OpenTelemetry endpoint for fleet-scale observability (optional)
        #[arg(long, default_value = "")]
        otel_endpoint: String,

        /// Trust layer for execution gate (1-5; 4=auto-execute, 3=requires review)
        #[arg(long, default_value_t = 4)]
        trust_layer: u8,
    },

    /// Manage bitwarden credentials
    Bitwarden {
        #[command(subcommand)]
        command: BitwardenCommand,
    },

    /// Pre-flight system validation
    Doctor {
        #[command(subcommand)]
        command: DoctorCommand,
    },

    /// Manage inference backend (Unsloth Studio vs Native)
    Backend {
        #[command(subcommand)]
        command: BackendCommand,
    },

    /// Discover available models across inference endpoints
    Models {
        #[command(subcommand)]
        command: ModelsCommand,
    },

    /// Manage tool registry
    Tool {
        #[command(subcommand)]
        command: ToolCommand,
    },

    /// Capability picker: toggle skills/tools on demand per session
    Capability {
        #[command(subcommand)]
        command: CapabilityCommand,
    },

    /// MCP client — connect to external MCP servers and call their tools
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },

    /// Workspace metrics (tests, modules, LoC, clippy)
    Metrics {
        #[command(subcommand)]
        command: MetricsCommand,
    },

    /// Spatial habitat: positioned computational state (ADR-003)
    Habitat {
        #[command(subcommand)]
        command: HabitatCommand,
    },

    /// Attempt graph: falsification record and triage queue (ADR-006)
    Attempts {
        #[command(subcommand)]
        command: AttemptsCommand,
    },

    /// Semantic decision-making via embedding similarity (Jev/SemIf pattern)
    Decide {
        #[arg(default_value = "evaluate")]
        subcmd: String,
        observation: Option<String>,
        criteria_file: Option<String>,
        #[arg(long, default_value = "hash")]
        backend: String,
        #[arg(long, default_value = "0.3")]
        threshold: f64,
        #[arg(short, long)]
        verbose: bool,
        /// Bypass cache and recompute decision
        #[arg(long, default_value = "false")]
        fresh: bool,
        /// Observation hash for feedback/metrics subcommands
        #[arg(long)]
        obs_hash: Option<String>,
        /// Outcome for feedback subcommand (correct/incorrect)
        #[arg(long)]
        outcome: Option<String>,
        /// Time window for metrics (e.g., "24h", "7d")
        #[arg(long, default_value = "all")]
        last: String,
        /// Decision ID for promote-rule subcommand
        #[arg(long)]
        decision_id: Option<i64>,
        /// Component name for learnings subcommand
        #[arg(long)]
        component: Option<String>,
    },

    /// Slow Friend daemon: tiered attention system (EXPL-005)
    SlowFriend {
        #[command(subcommand)]
        command: SlowFriendCommand,
    },

    /// Hermes-compatible memory tool (P2-1)
    Memory {
        #[command(subcommand)]
        command: MemoryCommand,
    },

    /// Home Assistant application-layer tools (P2-2)
    Ha {
        #[command(subcommand)]
        command: HaCommand,
    },

    /// Learning loop: analyze skill invocations and suggest improvements
    Learn {
        #[arg(default_value = "analyze")]
        subcmd: String,
        #[arg(long, default_value = "3")]
        min_invocations: usize,
    },

    /// Session search: find past sessions by topic or error type
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },

    /// Fleet orchestration via crabjar-conductor
    Fleet {
        #[command(subcommand)]
        command: FleetCommand,
    },

    /// Durable object checkpointing (resume from last checkpoint)
    Checkpoint {
        #[command(subcommand)]
        command: CheckpointCommand,
    },

    /// Decision provenance and approval workflow
    Approval {
        #[command(subcommand)]
        command: ApprovalCommand,
    },

    /// Durable session state via celld cells (agent lifecycle > machine lifecycle)
    Cell {
        #[command(subcommand)]
        command: CellCommand,
    },

    /// Sync declarative config from agent homes (.hermes/.unsloth) into .crabjar
    ConfigSync {
        #[command(subcommand)]
        command: ConfigSyncCommand,
    },
}

#[derive(Debug, Subcommand, Clone)]
pub enum MemoryCommand {
    /// Add a new memory entry
    Add { target: String, content: String },
    /// Patch an existing entry
    Patch {
        target: String,
        old_text: String,
        new_text: String,
    },
    /// Remove an entry by matching text within it
    Remove { target: String, old_text: String },
}

/// Home Assistant application-layer tools (P2-2 drop-in replacement blocker)
#[derive(Debug, Subcommand, Clone)]
pub enum HaCommand {
    /// Get the state of a single entity
    GetState {
        /// Entity ID (e.g. light.living_room)
        entity_id: String,
    },
    /// List entities by domain or all
    ListEntities {
        /// Optional domain filter (light, switch, sensor, etc.)
        #[arg(long)]
        domain: Option<String>,
    },
    /// Call a service on an entity
    CallService {
        /// Service domain (light, switch, climate, etc.)
        domain: String,
        /// Service name (turn_on, turn_off, set_temperature, etc.)
        service: String,
        /// Optional entity ID to target
        #[arg(long)]
        entity_id: Option<String>,
        /// Optional JSON data for the service call
        #[arg(long)]
        data: Option<String>,
    },
    /// List available services
    ListServices,
}

#[derive(Debug, Subcommand, Clone)]
pub enum ApprovalCommand {
    /// List pending approvals
    List {
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        app_name: Option<String>,
        #[arg(long)]
        impact_level: Option<String>,
    },
    /// Approve a change
    Approve { change_id: String },
    /// Reject a change with reason
    Reject {
        change_id: String,
        #[arg(short, long)]
        reason: String,
    },
    /// View approval history/audit trail
    History {
        change_id: Option<String>,
        #[arg(long)]
        actor: Option<String>,
    },
}

#[derive(Debug, Subcommand, Clone)]
pub enum CellCommand {
    /// Store a value in the session cell
    Put {
        /// Session identifier (maps to a celld cell)
        session: String,
        /// Key within the session
        key: String,
        /// JSON value to store
        value: String,
        /// Entry type for metadata (default: data)
        #[arg(long, default_value = "data")]
        r#type: String,
    },
    /// Retrieve a value from the session cell
    Get { session: String, key: String },
    /// List all entries in a session cell
    List { session: String },
    /// Delete an entry from the session cell
    Delete { session: String, key: String },
    /// Run a checkpointed workload with resume capability
    Workload {
        #[command(subcommand)]
        command: CellWorkloadCommand,
    },
}

#[derive(Debug, Subcommand, Clone)]
pub enum CellWorkloadCommand {
    /// Create a new checkpointed workload
    Create {
        session: String,
        name: String,
        /// Step descriptions (space-separated or multiple args)
        steps: Vec<String>,
    },
    /// Show workload status and progress
    Status { session: String, name: String },
    /// Execute the next pending step (simulated for demo)
    Step {
        session: String,
        name: String,
        /// Simulated result for this step
        #[arg(long, default_value = "ok")]
        result: String,
    },
    /// Resume a workload from its last checkpoint
    Resume { session: String, name: String },
}

#[derive(Debug, Subcommand, Clone)]
pub enum CheckpointCommand {
    /// Create a checkpoint for a task
    Create {
        task_id: String,
        #[arg(long)]
        state_file: Option<String>,
        #[arg(long)]
        message: Option<String>,
    },
    /// List checkpoints for a task
    List {
        task_id: String,
        #[arg(short, long, default_value = "10")]
        limit: usize,
    },
    /// Get the latest checkpoint for a task
    Latest { task_id: String },
    /// Show checkpoint details (including state)
    Show { id: String },
    /// Prune old checkpoints beyond retention policy
    Prune {
        task_id: Option<String>,
        #[arg(long)]
        keep_count: Option<usize>,
        #[arg(long)]
        max_age_days: Option<u32>,
    },
}

#[derive(Debug, Subcommand, Clone)]
pub enum FleetCommand {
    /// Submit kanban task as goal to conductor
    SubmitKanbanTask {
        task_id: String,
        #[arg(long, default_value = "http://localhost:8080")]
        conductor_url: String,
        #[arg(long, default_value = "")]
        token: String,
    },
}

#[derive(Debug, Subcommand, Clone)]
pub enum SessionCommand {
    /// Search past sessions for relevant context
    Search {
        query: String,
        #[arg(short, long, default_value = "5")]
        limit: usize,
    },
    /// Find sessions related to a specific topic
    Related { topic: String },
    /// Find past failures of a specific type
    Failures { error_type: String },
}

pub mod autonomy;
pub mod celld_session;
pub mod cli_capability_commands;
pub mod cli_commands;
pub mod cli_habitat_commands;
pub mod cli_tool_commands;
pub mod config_sync;
pub mod environment_awareness;
pub mod feedback_integration;
pub mod learning_loop;
pub mod skill_instrumentation;

pub use cli_capability_commands::{CapabilityCommand, CoreAction};
pub use cli_commands::*;

pub mod bitwarden;
pub mod crabjar_config;
pub mod doctor;
pub mod habitat_contract;
pub mod kanban_source;
pub mod knowledge_store;
pub mod project_loader;

pub use crabjar_config::ProjectConfig;
pub use project_loader::ProjectLoader;

pub fn cli() -> clap::Command {
    Cli::command()
}
