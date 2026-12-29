//! Generic habitat interface for crabjar terrarium experiments.
//!
//! A "habitat" is an isolated execution environment where agent workloads run.
//! The principle: isolation is not authority. The habitat provides the boundary;
//! CrabJar decides what the workload can do, what it receives, and what becomes permanent.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::process::Command;

/// Task to execute within a habitat.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    /// Identifier for this task execution.
    pub id: String,
    /// Rust source code to compile and run inside the habitat.
    pub executable: String,
    /// Arguments to pass to the executable.
    pub args: Vec<String>,
    /// Environment variables to set in the execution environment.
    pub env: HashMap<String, String>,
    /// Input files to provide (host_path -> guest_path).
    pub inputs: HashMap<String, PathBuf>,
    /// Expected output files (guest_path).
    pub outputs: Vec<PathBuf>,
    /// Timeout for task execution.
    pub timeout: Option<Duration>,
}

/// Result of a task execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Execution {
    /// Task ID this execution belongs to.
    pub task_id: String,
    /// Exit code (0 = success).
    pub exit_code: i32,
    /// Standard output captured from the task.
    pub stdout: String,
    /// Standard error captured from the task.
    pub stderr: String,
    /// Duration of execution.
    pub duration: Duration,
}

/// Artifacts collected from a habitat after execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifacts {
    /// Collected output files (guest_path -> content).
    pub files: HashMap<String, Vec<u8>>,
    /// Metadata about the collection.
    pub metadata: HashMap<String, String>,
}

/// Generic habitat interface that all execution environments implement.
#[async_trait::async_trait]
pub trait Habitat: Send + Sync {
    /// Provision resources needed by this habitat (e.g., pull container image).
    async fn provision(&self) -> Result<()>;

    /// Start the habitat environment (e.g., boot VM, start container).
    async fn start(&self) -> Result<()>;

    /// Execute a task within the habitat.
    async fn execute(&self, task: &Task) -> Result<Execution>;

    /// Collect artifacts produced by the task from the habitat.
    async fn collect(&self, outputs: &[PathBuf]) -> Result<Artifacts>;

    /// Terminate any running workload in the habitat.
    async fn terminate(&self) -> Result<()>;

    /// Destroy the habitat and release all resources.
    async fn destroy(&self) -> Result<()>;

    /// Habitat name for identification.
    fn name(&self) -> &str;
}

/// Redox OS habitat via redoxer toolchain in a rootless Podman container.
pub struct RedoxPodmanHabitat {
    image: String,
    workdir: PathBuf,
}

impl RedoxPodmanHabitat {
    pub fn new(image: &str) -> Self {
        Self {
            image: image.to_string(),
            workdir: std::env::temp_dir().join("crabjar-redox"),
        }
    }

    async fn podman(&self, args: &[&str]) -> Result<String> {
        let output = Command::new("podman").args(args).output().await?;
        if !output.status.success() {
            bail!("podman failed: {}", String::from_utf8_lossy(&output.stderr));
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

#[async_trait::async_trait]
impl Habitat for RedoxPodmanHabitat {
    async fn provision(&self) -> Result<()> {
        println!("Provisioning Redox habitat (pulling image)...");
        self.podman(&["pull", &self.image]).await?;
        println!("Image pulled successfully.");
        Ok(())
    }

    async fn start(&self) -> Result<()> {
        println!("Starting Redox habitat...");
        // For redoxer, "starting" means verifying the container can run.
        // Actual QEMU VM starts per-execution via `redoxer run`.
        let test = self
            .podman(&["run", "--rm", &self.image, "echo", "habitat ready"])
            .await?;
        if !test.contains("habitat ready") {
            bail!("Habitat start verification failed");
        }
        println!("Redox habitat started.");
        Ok(())
    }

    async fn execute(&self, task: &Task) -> Result<Execution> {
        let start = std::time::Instant::now();

        println!(
            "Building and executing task {} in Redox habitat...",
            task.id
        );

        // Build and run in a single container invocation to share filesystem
        let combined_cmd = format!(
            "cd /tmp && rm -rf crabjar-task && cargo init crabjar-task 2>&1 | tail -1 && cd crabjar-task && \
             cat > src/main.rs << 'RUSTEOF'\n{}\nRUSTEOF\nredoxer build 2>&1 | tail -3 && echo '=== BUILD COMPLETE ===' && redoxer run 2>&1",
            task.executable
        );

        let output = self
            .podman(&["run", "--rm", &self.image, "bash", "-c", &combined_cmd])
            .await?;

        let duration = start.elapsed();

        // Parse build vs run output
        let parts: Vec<&str> = output.split("=== BUILD COMPLETE ===").collect();
        let build_output = parts[0].to_string();
        let run_output = if parts.len() > 1 {
            parts[1].to_string()
        } else {
            String::new()
        };

        println!("Build output: {}", build_output.trim());
        println!("Run output: {}", run_output.trim());

        // Determine exit code
        let exit_code = if run_output.contains("error") || run_output.contains("panic") {
            1
        } else {
            0
        };

        Ok(Execution {
            task_id: task.id.clone(),
            exit_code,
            stdout: run_output,
            stderr: String::new(),
            duration,
        })
    }

    async fn collect(&self, _outputs: &[PathBuf]) -> Result<Artifacts> {
        // For redoxer, output is captured via stdout during execution.
        // Filesystem collection would require additional QEMU setup.
        Ok(Artifacts {
            files: HashMap::new(),
            metadata: HashMap::from([("habitat".to_string(), "redox-podman".to_string())]),
        })
    }

    async fn terminate(&self) -> Result<()> {
        // redoxer runs are ephemeral; no long-lived process to terminate.
        Ok(())
    }

    async fn destroy(&self) -> Result<()> {
        println!("Destroying Redox habitat...");
        tokio::fs::remove_dir_all(&self.workdir).await.ok();
        Ok(())
    }

    fn name(&self) -> &str {
        "redox-podman"
    }
}
