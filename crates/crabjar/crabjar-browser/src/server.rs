use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::process::{Child, Command};

/// Information about a browser target (page/tab).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetInfo {
    /// Unique target identifier.
    pub id: String,
    /// Target type (e.g., "page", "worker").
    #[serde(rename = "type")]
    pub target_type: String,
    /// Current URL of the target.
    pub url: String,
    /// Title of the page (if available).
    pub title: Option<String>,
}

/// Manages the lifecycle of an Obscura CDP server subprocess.
///
/// Spawns `obscura serve`, waits for it to become ready, and tracks
/// the port/WebSocket URL for client connections. The server process
/// is killed when this struct is dropped.
pub struct ObscuraServer {
    /// Port the CDP server is listening on.
    pub port: u16,
    /// WebSocket URL for browser-level connections.
    pub ws_url: String,
    /// The spawned obscura process (kept alive while server is active).
    #[allow(dead_code)]
    child: Child,
}

impl ObscuraServer {
    /// Spawn an Obscura CDP server on a random available port.
    ///
    /// Waits up to 30 seconds for the server to become ready by polling
    /// the HTTP endpoint. Returns the server handle with port and ws_url.
    pub async fn spawn() -> Result<Self> {
        // Find an available port by binding to 0
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .context("failed to bind to find available port")?;
        let port = listener.local_addr()?.port();
        drop(listener);

        tracing::info!(port, "spawning obscura serve");

        let child = Command::new("obscura")
            .arg("serve")
            .arg("--port")
            .arg(port.to_string())
            .arg("--headless")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("failed to spawn obscura serve")?;

        // Wait for the server to become ready by polling the HTTP endpoint
        let deadline = Instant::now() + Duration::from_secs(30);
        let base_url = format!("http://127.0.0.1:{port}");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()?;

        loop {
            if Instant::now() > deadline {
                anyhow::bail!("obscura serve did not become ready within 30s");
            }

            match client.get(format!("{base_url}/json/version")).send().await {
                Ok(resp) if resp.status().is_success() => break,
                Ok(_) => {}  // Non-success status, keep polling
                Err(_) => {} // Connection refused or timeout, keep polling
            }

            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        let ws_url = format!("ws://127.0.0.1:{port}");
        tracing::info!(port, ws_url, "obscura serve ready");

        Ok(Self {
            port,
            ws_url,
            child,
        })
    }

    /// List available browser targets from the CDP endpoint.
    pub async fn list_targets(&self) -> Result<Vec<TargetInfo>> {
        let url = format!("http://127.0.0.1:{}/json/list", self.port);
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()?;

        let resp = client
            .get(&url)
            .send()
            .await
            .context("failed to fetch target list")?;

        if !resp.status().is_success() {
            anyhow::bail!("target list request failed: {}", resp.status());
        }

        let targets: Vec<TargetInfo> = resp
            .json()
            .await
            .context("failed to parse target list response")?;

        Ok(targets)
    }

    /// Kill the obscura server process.
    pub async fn kill(&mut self) -> Result<()> {
        tracing::info!("killing obscura serve");
        self.child.kill().await.context("failed to kill obscura")?;
        Ok(())
    }
}

impl Drop for ObscuraServer {
    fn drop(&mut self) {
        // Best-effort cleanup; can't be async in Drop.
        let _ = self.child.start_kill();
    }
}
