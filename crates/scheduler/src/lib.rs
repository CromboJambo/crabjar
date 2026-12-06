//! crabjar-scheduler — cron job scheduling, workers, and watchers with execution gating.
//!
//! Unix philosophy: declarative job specs, compose via pipes/streams, one thing well.
//! Crabjar fundamental: observation does NOT equal permission — all actions go through guard.
//!
//! Two job types:
//! - **Command jobs**: execute shell commands through guard + worker pool
//! - **Agent jobs**: submit prompts to conductor for LLM-driven execution (Hermes-compatible)

pub mod agent_job;
pub mod agent_store;
pub mod conductor_client;
pub mod cron_parser;
pub mod cron_tool;
pub mod error;
mod r#loop;
pub mod scheduler;
pub mod watcher;
pub mod worker;

pub use agent_job::{CreateJobRequest, CronJob, JobStatus, ListJobsResponse, UpdateJobRequest};
pub use agent_store::CronStore;
pub use conductor_client::CronScheduler as AgentJobScheduler;
pub use cron_tool::handle_cronjob_manage;
pub use error::SchedulerError;
pub use r#loop::SchedulerLoop;
pub use scheduler::{JobSpec, Scheduler};
pub use watcher::Watcher;
pub use worker::WorkerPool;

/// Initialize the agent job store at the default location (~/.crabjar/dbs/cron.db).
pub fn init_agent_store() -> Result<CronStore, anyhow::Error> {
    let db_path = dirs::home_dir()
        .ok_or_else(|| anyhow::anyhow!("Could not determine home directory"))?
        .join(".crabjar/dbs/cron.db");
    CronStore::open(db_path)
}
