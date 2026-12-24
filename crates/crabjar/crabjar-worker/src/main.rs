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
        crabjar_worker::run_supervisor(config).await?;
    } else {
        crabjar_worker::run(config).await?;
    }
    Ok(())
}
