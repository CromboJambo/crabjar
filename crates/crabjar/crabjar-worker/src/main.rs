//! Crabjar Worker Agent Binary
//!
//! Registers with crabjar-conductor, polls for tasks, executes them locally.

use anyhow::Result;
use clap::Parser;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "crabjar-worker", version, about = "Crabjar fleet worker agent")]
struct Args {
    /// Conductor URL(s), comma-separated in priority order for failover
    /// (e.g. http://jambo:8091,http://ftw3:8091)
    #[arg(long, default_value = "http://localhost:8091")]
    conductor: String,

    /// Worker name (defaults to hostname)
    #[arg(long)]
    name: Option<String>,

    /// Additional capabilities (comma-separated)
    #[arg(long)]
    capabilities: Option<String>,

    /// Run in supervisor mode: heartbeat to the conductor with the local
    /// model inventory instead of registering as a task-polling worker
    #[arg(long)]
    supervisor: bool,

    /// Locally hosted models for supervisor mode: name=url,name=url
    #[arg(long, default_value = "")]
    models: String,

    /// Root containing target repos for supervisor deployments (mounted
    /// read-only into sandboxes)
    #[arg(long, default_value = "/home/crombo/projects/active")]
    repo_root: String,

    /// Per-deployment workspace root for supervisor mode
    /// (default: $HOME/crabjar-deployments)
    #[arg(long)]
    workspace_root: Option<String>,

    /// Max concurrent sandbox deployments in supervisor mode
    #[arg(long, default_value_t = 2)]
    max_concurrent: usize,

    /// riod unix socket for cage-enforced deployment sandboxes
    /// (e.g. /run/riod.sock; requires the riod daemon running with --cgroups)
    #[arg(long)]
    riod_socket: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    // Setup logging
    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().init();

    let mut config = crabjar_worker::WorkerConfig {
        conductor_urls: crabjar_worker::parse_conductor_list(&args.conductor),
        models: crabjar_worker::parse_models_list(&args.models),
        ..Default::default()
    };
    if let Some(name) = args.name {
        config.name = name;
    }
    if let Some(caps) = args.capabilities {
        for cap in caps.split(',') {
            config.capabilities.push(cap.trim().to_string());
        }
    }

    if args.supervisor {
        let sup_config = crabjar_worker::SupervisorConfig {
            repo_root: args.repo_root.into(),
            workspace_root: match args.workspace_root {
                Some(w) => w.into(),
                None => std::env::var("HOME")
                    .map(|h| std::path::Path::new(&h).join("crabjar-deployments"))
                    .unwrap_or_else(|_| "/tmp/crabjar-deployments".into()),
            },
            max_concurrent: args.max_concurrent,
            riod_socket: args.riod_socket.map(std::path::PathBuf::from),
            riod_client_id: format!("crabjar-supervisor:{}", config.name),
        };
        crabjar_worker::run_supervisor(config, sup_config).await?;
    } else {
        crabjar_worker::run(config).await?;
    }
    Ok(())
}
