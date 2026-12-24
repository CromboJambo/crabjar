//! Crabjar Worker Agent
//!
//! Lightweight agent that registers with crabjar-conductor, polls for tasks,
//! executes them locally, and reports results.

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tracing::{debug, error, info, warn};

/// Worker configuration.
pub struct WorkerConfig {
    /// Conductor endpoints in priority order. The worker registers with the
    /// first reachable one and fails over to the next on sustained network
    /// failures (see `ConductorPool`).
    pub conductor_urls: Vec<String>,
    pub name: String,
    pub capabilities: Vec<String>,
    /// Locally hosted models reported by supervisor mode (`--models`).
    /// Unused in worker/task-polling mode.
    pub models: Vec<ModelSpec>,
}

/// A locally hosted model a supervisor reports to the conductor.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelSpec {
    pub name: String,
    pub url: String,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        let hostname = env::var("HOSTNAME").unwrap_or_else(|_| "unknown".to_string());

        // Auto-detect some basic capabilities
        let mut caps = vec![];
        if let Ok(output) = Command::new("uname").arg("-s").output() {
            let os = String::from_utf8_lossy(&output.stdout).trim().to_string();
            caps.push(format!("os:{os}"));
        }

        Self {
            conductor_urls: vec!["http://localhost:8091".to_string()],
            name: hostname,
            capabilities: caps,
            models: vec![],
        }
    }
}

/// Parse a comma-separated conductor URL list (priority order), trimming
/// whitespace and dropping empties.
pub fn parse_conductor_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// Parse a `name=url,name=url` model inventory list. Malformed entries
/// (missing `=`, empty name or url) are skipped rather than fatal — a typo
/// in one model shouldn't brick supervisor startup.
pub fn parse_models_list(raw: &str) -> Vec<ModelSpec> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|entry| {
            let (name, url) = entry.split_once('=')?;
            let name = name.trim();
            let url = url.trim();
            if name.is_empty() || url.is_empty() {
                return None;
            }
            Some(ModelSpec {
                name: name.to_string(),
                url: url.to_string(),
            })
        })
        .collect()
}

#[derive(Debug, Deserialize)]
struct RegisterResponse {
    status: String,
    worker_id: Option<String>,
    auth_token: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TasksResponse {
    tasks: Vec<TaskInfo>,
}

#[derive(Debug, Deserialize)]
struct TaskInfo {
    id: String,
    goal_id: String,
    command: String,
}

#[derive(Serialize)]
struct ReportBody<'a> {
    status: &'a str,
    result: Option<&'a str>,
}

/// Shared worker state (auth token + lifecycle).
struct WorkerState {
    auth_token: Option<String>,
    /// When the current auth_token was issued/received — drives proactive refresh.
    token_issued_at: Option<Instant>,
    /// Worker name (used for /workers/login re-authentication).
    worker_name: String,
}

impl WorkerState {
    fn new(worker_name: String) -> Self {
        Self {
            auth_token: None,
            token_issued_at: None,
            worker_name,
        }
    }
}

/// Prioritized conductor endpoints with active-passive failover.
///
/// The pool only advances after the caller has successfully re-registered on
/// the next endpoint (`activate`), so the active URL and the auth token never
/// diverge. Pure state machine — unit-testable without a network.
pub struct ConductorPool {
    urls: Vec<String>,
    active: usize,
    consecutive_net_failures: u32,
    polls_since_switch: u32,
}

impl ConductorPool {
    pub fn new(urls: Vec<String>) -> Self {
        debug_assert!(!urls.is_empty(), "conductor URL list must not be empty");
        Self {
            urls,
            active: 0,
            consecutive_net_failures: 0,
            polls_since_switch: 0,
        }
    }

    pub fn active_url(&self) -> &str {
        &self.urls[self.active]
    }

    pub fn primary_url(&self) -> &str {
        &self.urls[0]
    }

    pub fn is_fallback(&self) -> bool {
        self.active != 0
    }

    /// Record a network-level conductor failure (unreachable/timeout).
    pub fn note_network_failure(&mut self) {
        self.consecutive_net_failures += 1;
    }

    /// Index of the next endpoint when the failure threshold is met and a
    /// further endpoint exists; `None` means stay put (below threshold or
    /// the list is exhausted).
    pub fn failover_target(&self, threshold: u32) -> Option<usize> {
        if self.consecutive_net_failures >= threshold && self.active + 1 < self.urls.len() {
            Some(self.active + 1)
        } else {
            None
        }
    }

    /// Switch to endpoint `idx` and reset counters. Call only after a
    /// successful registration against that endpoint.
    pub fn activate(&mut self, idx: usize) {
        self.active = idx.min(self.urls.len() - 1);
        self.consecutive_net_failures = 0;
        self.polls_since_switch = 0;
    }

    /// Record a successful conductor interaction (resets the failure streak).
    pub fn note_success(&mut self) {
        self.consecutive_net_failures = 0;
    }

    /// Count one poll cycle. While running on a fallback endpoint, returns
    /// true every `probe_interval` polls so the caller can probe whether the
    /// primary recovered (failback). The counter resets when a probe fires.
    pub fn note_poll(&mut self, probe_interval: u32) -> bool {
        self.polls_since_switch += 1;
        if self.is_fallback() && self.polls_since_switch >= probe_interval.max(1) {
            self.polls_since_switch = 0;
            true
        } else {
            false
        }
    }
}

/// Consecutive network-level poll failures before failing over to the next
/// conductor endpoint. Two keeps a single flaky request from bouncing the
/// worker while still failing over within ~2 poll cycles.
const FAILOVER_FAILURE_THRESHOLD: u32 = 2;
/// Poll cycles between primary-recovery probes while running on a fallback.
const FAILOVER_PROBE_POLLS: u32 = 6;

/// True for connection-level failures (conductor unreachable / DNS / timeout),
/// as opposed to HTTP-level errors where the conductor is alive but answering
/// with an error status — only the former should drive failover.
fn is_network_err(e: &anyhow::Error) -> bool {
    e.downcast_ref::<reqwest::Error>()
        .is_some_and(|re| re.is_connect() || re.is_timeout())
}

/// Probe the primary conductor's public /fleet/status; when reachable,
/// re-register there and switch back. Registration happens BEFORE the pool
/// switch so the active endpoint and auth token never diverge.
async fn try_failback(
    client: &reqwest::Client,
    config: &WorkerConfig,
    pool: &mut ConductorPool,
    state: &Arc<Mutex<WorkerState>>,
    worker_id: &mut String,
) {
    let primary = pool.primary_url().to_string();
    let probe = format!("{primary}/fleet/status");
    let reachable = client
        .get(&probe)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false);
    if !reachable {
        debug!(primary = %primary, "Primary conductor still unreachable — staying on fallback");
        return;
    }
    match register(client, config, &primary).await {
        Ok((new_id, tok)) => {
            pool.activate(0);
            *worker_id = new_id;
            let mut s = state.lock().await;
            s.auth_token = Some(tok);
            s.token_issued_at = Some(Instant::now());
            drop(s);
            info!(conductor = %primary, "Primary conductor recovered — FAILED BACK");
        }
        Err(e) => warn!(
            conductor = %primary,
            error = %e,
            "Failback registration failed — staying on fallback"
        ),
    }
}

/// Main worker loop.
pub async fn run(config: WorkerConfig) -> Result<()> {
    info!(
        name = %config.name,
        conductors = %config.conductor_urls.join(","),
        "Starting crabjar-worker"
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;

    let state = Arc::new(Mutex::new(WorkerState::new(config.name.clone())));
    let mut pool = ConductorPool::new(config.conductor_urls.clone());

    // Register with conductor — try each endpoint in priority order so the
    // worker can start even while its primary conductor is down.
    let mut registered = None;
    for (idx, url) in config.conductor_urls.iter().enumerate() {
        match register(&client, &config, url).await {
            Ok(rt) => {
                registered = Some((idx, rt));
                break;
            }
            Err(e) => warn!(
                conductor = %url,
                error = %e,
                "Registration failed — trying next conductor"
            ),
        }
    }
    let (active_idx, (worker_id, auth_token)) = registered
        .ok_or_else(|| anyhow!("No conductor reachable for registration"))?;
    pool.activate(active_idx);
    info!(
        worker_id = %worker_id,
        conductor = pool.active_url(),
        "Registered with conductor"
    );

    {
        let mut s = state.lock().await;
        s.auth_token = Some(auth_token);
        s.token_issued_at = Some(Instant::now());
    }

    // Main poll loop
    let mut last_heartbeat = Instant::now();
    let heartbeat_interval = Duration::from_secs(30);
    let mut worker_id = worker_id;

    loop {
        // Clone per cycle: pool is mutated in the error paths below.
        let conductor = pool.active_url().to_string();

        // Proactive token refresh: conductor JWTs expire (~1h default TTL) and
        // BOTH /tasks/for-worker (poll) and /tasks/{id}/result (report) are
        // JWT-protected — a stale token silently bricks the worker while its
        // public heartbeats keep it looking online. Re-login via the public
        // /workers/login endpoint before expiry.
        if token_needs_refresh(&state).await {
            match relogin(&client, &conductor, &config.name).await {
                Ok((new_worker_id, new_token)) => {
                    if new_worker_id != worker_id {
                        warn!(
                            old = %worker_id,
                            new = %new_worker_id,
                            "Conductor issued a different worker_id on login — adopting it"
                        );
                        worker_id = new_worker_id;
                    }
                    let mut s = state.lock().await;
                    s.auth_token = Some(new_token);
                    s.token_issued_at = Some(Instant::now());
                    drop(s);
                    info!("Auth token refreshed proactively via /workers/login");
                }
                Err(e) => {
                    warn!(error = %e, "Proactive token refresh failed — retrying next cycle");
                }
            }
        }

        // Send periodic heartbeat
        if last_heartbeat.elapsed() >= heartbeat_interval {
            send_heartbeat(&client, &conductor, &worker_id, &state).await;
            last_heartbeat = Instant::now();
        }

        match poll_for_tasks(&client, &conductor, &worker_id, &state).await {
            Ok(Some(task)) => {
                pool.note_success();
                info!(task_id = %task.id, goal_id = %task.goal_id, "Received task");
                let result = execute_task(&task.command).await;

                match report_result(
                    &client,
                    &conductor,
                    &task.id,
                    "completed",
                    result.output.as_deref(),
                    &state,
                )
                .await
                {
                    Ok(()) => info!(task_id = %task.id, "Task completed and reported"),
                    Err(e) => {
                        error!(task_id = %task.id, error = %e, "Failed to report task result");
                    }
                }
            }
            Ok(None) => {
                pool.note_success();
                // No tasks available, wait before polling again
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            Err(e) => {
                if is_network_err(&e) {
                    // Conductor unreachable: count toward failover. The pool
                    // only switches after a successful re-registration on the
                    // next endpoint, so state and token never diverge; while
                    // registration keeps failing we simply retry each cycle.
                    pool.note_network_failure();
                    if let Some(next_idx) = pool.failover_target(FAILOVER_FAILURE_THRESHOLD) {
                        let next = config.conductor_urls[next_idx].clone();
                        match register(&client, &config, &next).await {
                            Ok((new_id, tok)) => {
                                pool.activate(next_idx);
                                worker_id = new_id;
                                let mut s = state.lock().await;
                                s.auth_token = Some(tok);
                                s.token_issued_at = Some(Instant::now());
                                drop(s);
                                warn!(
                                    conductor = %next,
                                    "CONDUCTOR FAILOVER — re-registered on fallback endpoint"
                                );
                            }
                            Err(re) => error!(
                                conductor = %next,
                                error = %re,
                                "Failover registration failed — retrying next cycle"
                            ),
                        }
                    }
                } else {
                    warn!(error = %e, "Error polling for tasks");
                }
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        }

        // While running on a fallback endpoint, periodically probe the primary
        // and fail back when it recovers.
        if pool.note_poll(FAILOVER_PROBE_POLLS) {
            try_failback(&client, &config, &mut pool, &state, &mut worker_id).await;
        }
    }
}

/// Probe one model endpoint. ANY HTTP response counts as healthy — a 401
/// from an auth-gated server still proves the model service is up; only
/// connection errors/timeouts mean down. Never fails: returns the probe
/// result as JSON for the heartbeat body.
async fn probe_model(client: &reqwest::Client, model: &ModelSpec) -> serde_json::Value {
    let started = Instant::now();
    match client
        .get(&model.url)
        .timeout(Duration::from_secs(3))
        .send()
        .await
    {
        Ok(resp) => serde_json::json!({
            "name": model.name,
            "url": model.url,
            "healthy": true,
            "status": resp.status().as_u16(),
            "latency_ms": started.elapsed().as_millis(),
        }),
        Err(e) => serde_json::json!({
            "name": model.name,
            "url": model.url,
            "healthy": false,
            "error": e.to_string(),
        }),
    }
}

/// One supervisor heartbeat cycle: probe all configured models concurrently,
/// then POST the inventory to the public `/workers/heartbeat/supervisor`
/// endpoint (upserts by id — no registration step needed).
async fn supervisor_heartbeat_cycle(
    client: &reqwest::Client,
    conductor_url: &str,
    config: &WorkerConfig,
    ready: bool,
) -> Result<()> {
    let mut set = tokio::task::JoinSet::new();
    for model in &config.models {
        // JoinSet requires 'static futures: clone the Arc-backed client and
        // the (tiny) ModelSpec into each task.
        let client = client.clone();
        let model = model.clone();
        set.spawn(async move { probe_model(&client, &model).await });
    }
    let mut models_json = Vec::new();
    while let Some(probed) = set.join_next().await {
        models_json.push(probed.unwrap_or_else(|e| {
            serde_json::json!({ "healthy": false, "error": format!("probe task failed: {e}") })
        }));
    }
    // Stable ordering regardless of probe completion order.
    models_json.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });
    let healthy = models_json
        .iter()
        .filter(|m| m["healthy"] == serde_json::Value::Bool(true))
        .count();

    let body = serde_json::json!({
        "id": config.name,
        "ready": ready,
        "health": {
            "host": config.name,
            "worker_version": env!("CARGO_PKG_VERSION"),
            "git_sha": env!("CRABJAR_GIT_SHA"),
            "build_date": env!("CRABJAR_BUILD_DATE"),
            "models": models_json,
            "model_count": models_json.len(),
            "healthy_models": healthy,
        }
    });

    let url = format!("{conductor_url}/workers/heartbeat/supervisor");
    let resp = client.post(&url).json(&body).send().await?;
    if !resp.status().is_success() {
        return Err(anyhow!("Supervisor heartbeat failed: {}", resp.status()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Supervisor deployment machinery (Phase B)
// ---------------------------------------------------------------------------

/// Execution settings for supervisor mode: where deployments run and how
/// many at once.
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    /// Root containing target repositories; repos are mounted read-only into
    /// sandboxes at `/workspace/<repo>` (same convention as the validated
    /// scripts/supervisor-agent.sh flow).
    pub repo_root: PathBuf,
    /// Per-deployment workspace root. Each deployment gets
    /// `<workspace_root>/<deployment_id>/{workspace,config,task-spec.json,agent.log}`.
    pub workspace_root: PathBuf,
    /// Max concurrent sandbox executions (bash agent's MAX_CONCURRENT).
    pub max_concurrent: usize,
    /// riod unix socket for cage-enforced sandboxes. When set, each deployment
    /// gets a riod allocation whose cgroup carries the task's resource limits;
    /// podman runs `--cgroups-disabled` and joins the cage via add_process.
    /// None = podman-managed limits only (with retry-without-limits fallback).
    pub riod_socket: Option<PathBuf>,
    /// client_id presented to riod for allocations (e.g. "crabjar-supervisor:ftw3").
    pub riod_client_id: String,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
        Self {
            repo_root: PathBuf::from("/home/crombo/projects/active"),
            workspace_root: Path::new(&home).join("crabjar-deployments"),
            max_concurrent: 2,
            riod_socket: None,
            riod_client_id: "crabjar-supervisor".to_string(),
        }
    }
}

/// Resource limits from a task spec — mirrors the conductor's `TaskResources`
/// (only the fields that affect sandbox execution).
#[derive(Debug, Clone, Deserialize)]
pub struct DeploymentResources {
    #[serde(default = "default_cpus")]
    pub cpu: u32,
    #[serde(default = "default_memory_mb")]
    pub memory_mb: u32,
}

// Manual impl so a wholly-absent `resources` key gets the same defaults as
// a partial one (derived Default would zero them via serde's container default).
impl Default for DeploymentResources {
    fn default() -> Self {
        Self {
            cpu: default_cpus(),
            memory_mb: default_memory_mb(),
        }
    }
}

fn default_cpus() -> u32 {
    2
}
fn default_memory_mb() -> u32 {
    4096
}
fn default_timeout_seconds() -> u64 {
    3600
}

/// The subset of the conductor's `TaskSpec` a supervisor actually uses.
/// Everything else (title, context, outcome) passes through to the sandbox
/// verbatim via task-spec.json.
#[derive(Debug, Clone, Deserialize)]
pub struct DeploymentTask {
    pub id: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub resources: DeploymentResources,
    #[serde(default = "default_timeout_seconds")]
    pub timeout_seconds: u64,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
}

/// One pending deployment as returned by `GET /workers/deployments/pending/{id}`.
/// `task_spec` stays raw so the on-disk copy matches what was submitted.
#[derive(Debug, Clone, Deserialize)]
pub struct PendingDeployment {
    pub id: String,
    pub task_spec: serde_json::Value,
}

/// Default in-sandbox script when a task spec carries no `command`: proves
/// sandbox + spec mount + workspace work and writes a structured outcome.
/// Image-agnostic (no jq/git assumptions).
const DEFAULT_VALIDATION_SCRIPT: &str = r#"set -e
echo "=== crabjar supervisor: default validation ==="
echo "--- task-spec.json ---"
cat /task-spec.json
echo "--- /workspace ---"
ls -la /workspace || true
printf '{"status":"completed","message":"default validation passed","validator":"crabjar-worker supervisor"}\n' > /workspace/outcome.json
echo "=== validation complete ==="
"#;

/// Check podman availability once at startup. Gates `ready` — the conductor
/// refuses to route deployments to a not-ready supervisor.
async fn check_podman() -> bool {
    tokio::process::Command::new("podman")
        .arg("--version")
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Poll pending deployments addressed to this supervisor (public endpoint).
async fn poll_pending_deployments(
    client: &reqwest::Client,
    conductor_url: &str,
    supervisor_id: &str,
) -> Result<Vec<PendingDeployment>> {
    let url = format!("{conductor_url}/workers/deployments/pending/{supervisor_id}");
    let resp: serde_json::Value = client.get(&url).send().await?.json().await?;
    if resp["status"].as_str() != Some("ok") {
        return Err(anyhow!("pending-deployment poll rejected: {resp}"));
    }
    Ok(serde_json::from_value(resp["pending"].clone())?)
}

/// Report a deployment status transition (public endpoint; the conductor
/// side is typed, so malformed bodies are rejected there with 422).
async fn report_deployment_status(
    client: &reqwest::Client,
    conductor_url: &str,
    deployment_id: &str,
    status: &str,
    sandbox_id: Option<&str>,
    outcome: Option<&serde_json::Value>,
    error: Option<&str>,
) -> Result<()> {
    let body = serde_json::json!({
        "status": status,
        "sandbox_id": sandbox_id,
        "outcome": outcome,
        "error": error,
    });
    let url = format!("{conductor_url}/workers/deployments/{deployment_id}/status");
    let resp = client.post(&url).json(&body).send().await?;
    if !resp.status().is_success() {
        return Err(anyhow!("deployment status report failed: {}", resp.status()));
    }
    Ok(())
}

/// Keep the last `max_chars` of a string (error tails for the conductor).
fn tail_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    s.chars().skip(count - max_chars).collect()
}

/// True when podman failed because cgroup resource limits cannot be applied
/// — rootless without a delegated cgroup subtree (common on dinit/non-systemd
/// hosts). The failure happens at container setup, before the task command
/// runs, so a retry without limits is side-effect-safe.
fn cgroup_limits_error(log: &str) -> bool {
    log.contains("cannot set limits without cgroups")
}

/// A granted riod allocation used as a sandbox cage.
#[derive(Debug)]
struct RiodCage {
    allocation_id: String,
}

/// Minimal riod JSON-RPC client over a unix socket. One short-lived connection
/// per call — the supervisor talks to riod a handful of times per deployment,
/// so pooling isn't worth the lifecycle complexity. Critical protocol detail
/// (from riod-client's documented pitfalls): half-close the write side after
/// sending, or the daemon waits for EOF before responding.
struct RiodClient {
    socket: PathBuf,
    client_id: String,
}

impl RiodClient {
    fn new(socket: PathBuf, client_id: String) -> Self {
        Self { socket, client_id }
    }

    /// Send one JSON-RPC call and return the `result` object. riod frames
    /// newline-delimited JSON (server loops on `read_line`), so: write the
    /// request, append a newline, read exactly one response line, then drop —
    /// the EOF closes the server side. (`read_to_string` would wait forever
    /// for an EOF that never comes while the server loops back for more
    /// requests.) Success envelope is uniform: `{success: true, data: {...}}`;
    /// errors carry `{success: false, data: {error}}` or a top-level `error`.
    async fn call(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let mut stream = tokio::net::UnixStream::connect(&self.socket).await?;
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        stream.write_all(req.to_string().as_bytes()).await?;
        stream.write_all(b"\n").await?;
        stream.flush().await?;
        let mut reader = tokio::io::BufReader::new(&mut stream);
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        drop(reader); // ends the &mut borrow
        drop(stream);

        let resp: serde_json::Value = serde_json::from_str(line.trim())
            .map_err(|e| anyhow!("riod {method}: malformed response: {e}"))?;
        if let Some(err) = resp.get("error") {
            // riod's error_response nests the detail under error.data.error.
            let detail = err["data"]["error"]
                .as_str()
                .or(err["message"].as_str())
                .unwrap_or("unknown error");
            return Err(anyhow!("riod {method}: {detail}"));
        }
        let result = resp
            .get("result")
            .ok_or_else(|| anyhow!("riod {method}: missing result"))?;
        if result["success"] == serde_json::Value::Bool(false) {
            let detail = result["data"]["error"]
                .as_str()
                .or(result["data"]["message"].as_str())
                .unwrap_or("unknown");
            return Err(anyhow!("riod {method} rejected: {detail}"));
        }
        Ok(result.clone())
    }

    /// Allocate a CPU-only cage sized to the task's resources. The daemon
    /// (running as root) creates /sys/fs/cgroup/riod/<id> with memory.max and
    /// cpu.max already set — enforcement that works on dinit hosts where
    /// rootless podman has no delegated cgroup subtree of its own.
    async fn allocate(&self, memory_mb: u32, cpus: u32, timeout_seconds: u64) -> Result<RiodCage> {
        let params = serde_json::json!({
            "client_id": self.client_id,
            "purpose": "deployment",
            "gpus": [],
            "ram_mb": memory_mb,
            "cpu_percent": (cpus.max(1) as f32) * 100.0,
            "ttl_secs": timeout_seconds.saturating_add(60),
        });
        let result = self.call("resources.allocate", params).await?;
        let alloc = &result["data"]["allocation"];
        let id = alloc["id"]
            .as_str()
            .ok_or_else(|| anyhow!("riod allocate: missing allocation id"))?;
        // cgroup_path null => daemon runs without --cgroups: the "cage" would
        // carry no limits, so release and fall back to podman-managed limits.
        if !alloc["cgroup_path"].is_string() {
            let _ = self.release(id).await;
            return Err(anyhow!(
                "riod granted allocation without cgroup enforcement (daemon needs --cgroups)"
            ));
        }
        Ok(RiodCage {
            allocation_id: id.to_string(),
        })
    }

    /// Move a process into the allocation's cage. riod writes cgroup.procs as
    /// root, so the unprivileged supervisor never needs write access to the
    /// cage itself. Call immediately after spawn: podman forks conmon/crun
    /// later in its startup, and they inherit the cage.
    async fn add_process(&self, allocation_id: &str, pid: u32) -> Result<()> {
        self.call(
            "resources.add_process",
            serde_json::json!({
                "allocation_id": allocation_id,
                "client_id": self.client_id,
                "pid": pid,
            }),
        )
        .await
        .map(|_| ())
    }

    async fn release(&self, allocation_id: &str) -> Result<()> {
        self.call(
            "resources.release",
            serde_json::json!({
                "allocation_id": allocation_id,
                "client_id": self.client_id,
            }),
        )
        .await
        .map(|_| ())
    }
}

/// Execute one deployment end-to-end: workspace setup → Podman sandbox
/// (with timeout) → structured status reporting. Mirrors the flow validated
/// by scripts/supervisor-agent.sh (Nov 2026), with three upgrades: raw spec
/// passthrough, parsed outcome.json forwarding, and explicit container kill
/// on timeout.
async fn execute_deployment(
    client: reqwest::Client,
    conductor_url: String,
    dep: PendingDeployment,
    sup: SupervisorConfig,
) {
    let deployment_id = dep.id.clone();
    let short: String = dep.id.chars().take(8).collect();
    let container_name = format!("cj-deploy-{short}-{}", std::process::id());
    let workspace_dir = sup.workspace_root.join(&dep.id);

    // Malformed specs are reported failed rather than silently skipped —
    // otherwise they would be re-polled forever.
    let task: DeploymentTask = match serde_json::from_value(dep.task_spec.clone()) {
        Ok(t) => t,
        Err(e) => {
            error!(deployment_id = %dep.id, error = %e, "Deployment has invalid task spec");
            let _ = report_deployment_status(
                &client,
                &conductor_url,
                &dep.id,
                "failed",
                None,
                None,
                Some(&format!("invalid task spec: {e}")),
            )
            .await;
            return;
        }
    };

    // Workspace layout (same as supervisor-agent.sh).
    let ws = workspace_dir.join("workspace");
    let cfg_dir = workspace_dir.join("config");
    let spec_path = workspace_dir.join("task-spec.json");
    let log_path = workspace_dir.join("agent.log");
    let dirs = tokio::join!(
        tokio::fs::create_dir_all(&ws),
        tokio::fs::create_dir_all(&cfg_dir)
    );
    if let Err(e) = dirs.0.and(dirs.1) {
        error!(deployment_id = %deployment_id, error = %e, "Workspace setup failed");
        let _ = report_deployment_status(
            &client,
            &conductor_url,
            &deployment_id,
            "failed",
            None,
            None,
            Some(&format!("workspace setup failed: {e}")),
        )
        .await;
        return;
    }
    let spec_json =
        serde_json::to_string_pretty(&dep.task_spec).unwrap_or_else(|_| "{}".to_string());
    if let Err(e) = tokio::fs::write(&spec_path, spec_json).await {
        error!(deployment_id = %deployment_id, error = %e, "Task spec write failed");
        let _ = report_deployment_status(
            &client,
            &conductor_url,
            &deployment_id,
            "failed",
            None,
            None,
            Some(&format!("task spec write failed: {e}")),
        )
        .await;
        return;
    }

    // Digest-pinned per ADR-019 Phase 1 — tag drift can't change the sandbox
    // environment under a pinned task spec. Refresh the digest deliberately
    // (verify the new image, then bump); see ADR ongoing concerns.
    let image = task
        .image
        .clone()
        .unwrap_or_else(|| {
            "docker.io/library/alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc"
                .to_string()
        });
    let repo_path = sup.repo_root.join(&task.repo);
    let repo_mounted = !task.repo.is_empty()
        && std::fs::read_dir(&repo_path)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false);

    // Report running BEFORE starting the sandbox: if this fails, leave the
    // deployment pending for a retry next cycle instead of executing
    // untrackable work (and avoid double-pickup while status is in flight).
    if let Err(e) = report_deployment_status(
        &client,
        &conductor_url,
        &deployment_id,
        "running",
        Some(&container_name),
        None,
        None,
    )
    .await
    {
        warn!(
            deployment_id = %deployment_id,
            error = %e,
            "Could not report 'running' — deferring deployment to next cycle"
        );
        return;
    }

    // riod cage allocation (Phase B.5): the root daemon creates a cgroup with
    // the task's limits; podman runs --cgroups-disabled and joins the cage via
    // add_process, so enforcement works even where rootless podman has no
    // delegated cgroup subtree. Any failure falls back to podman-managed limits.
    let riod = sup
        .riod_socket
        .as_ref()
        .map(|p| RiodClient::new(p.clone(), sup.riod_client_id.clone()));
    let mut cage: Option<RiodCage> = None;
    if let Some(riod) = &riod {
        match riod
            .allocate(task.resources.memory_mb, task.resources.cpu, task.timeout_seconds)
            .await
        {
            Ok(c) => {
                info!(
                    deployment_id = %deployment_id,
                    allocation_id = %c.allocation_id,
                    "riod cage allocated"
                );
                cage = Some(c);
            }
            Err(e) => warn!(
                deployment_id = %deployment_id,
                error = %e,
                "riod allocation failed — falling back to podman resource limits"
            ),
        }
    }
    let use_cage = cage.is_some();

    let build = |use_cage: bool| {
        let mut cmd = tokio::process::Command::new("podman");
        cmd.arg("run")
            .arg("--rm")
            .arg("--name")
            .arg(&container_name)
            .arg("--network")
            .arg("host");
        if use_cage {
            // Limits come from the riod cage; podman must not manage cgroups.
            cmd.arg("--cgroups").arg("disabled");
        } else {
            cmd.arg("--memory")
                .arg(format!("{}m", task.resources.memory_mb))
                .arg("--cpus")
                .arg(task.resources.cpu.to_string());
        }
        cmd.arg("-v")
            .arg(format!("{}:/workspace", ws.display()))
            .arg("-v")
            .arg(format!("{}:/config", cfg_dir.display()))
            .arg("-v")
            .arg(format!("{}:/task-spec.json:ro", spec_path.display()))
            .arg("-e")
            .arg("CRABJAR_TASK_SPEC=/task-spec.json")
            .arg("-e")
            .arg(format!("CRABJAR_DEPLOYMENT_ID={deployment_id}"))
            .arg("-w")
            .arg("/workspace");
        if repo_mounted {
            cmd.arg("--mount").arg(format!(
                "type=bind,src={},dst=/workspace/{},ro",
                repo_path.display(),
                task.repo
            ));
        }
        cmd.arg(&image);
        match task.command.as_deref() {
            Some(command) => {
                cmd.arg("sh").arg("-c").arg(command);
            }
            None => {
                cmd.arg("sh").arg("-c").arg(DEFAULT_VALIDATION_SCRIPT);
            }
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        cmd
    };

    info!(
        deployment_id = %deployment_id,
        container = %container_name,
        image = %image,
        repo_mounted = repo_mounted,
        enforcement = if use_cage { "riod-cage" } else { "podman-limits" },
        "Starting sandbox"
    );
    let timeout_dur = Duration::from_secs(task.timeout_seconds.max(1));
    let started = Instant::now();
    let mut limits_applied = true;
    let mut enforcement = if use_cage { "riod-cage" } else { "podman-limits" };

    // Spawn first (not output()) so the podman pid can join the cage before
    // podman forks conmon/crun — they inherit the cage membership.
    let child = match build(use_cage).spawn() {
        Ok(c) => c,
        Err(e) => {
            error!(deployment_id = %deployment_id, error = %e, "Sandbox spawn failed");
            if let (Some(riod), Some(c)) = (&riod, &cage) {
                let _ = riod.release(&c.allocation_id).await;
            }
            let _ = report_deployment_status(
                &client,
                &conductor_url,
                &deployment_id,
                "failed",
                None,
                None,
                Some(&format!("sandbox spawn failed: {e}")),
            )
            .await;
            return;
        }
    };

    // Join the riod cage (podman pid) before conmon/crun fork and inherit it.
    // cage.is_some() implies riod.is_some(), so the tuple match suffices.
    let joined = match (&riod, cage.as_ref(), child.id()) {
        (Some(riod), Some(c), Some(pid)) => riod.add_process(&c.allocation_id, pid).await,
        _ => Ok(()), // no cage to join
    };
    if let Err(e) = joined {
        warn!(
            deployment_id = %deployment_id,
            error = %e,
            "Could not join riod cage — running without resource enforcement"
        );
        enforcement = "none";
        limits_applied = false;
    }

    let mut run = tokio::time::timeout(timeout_dur, child.wait_with_output()).await;

    // Fallback (podman-limits mode only): rootless podman on hosts without a
    // delegated cgroup subtree fails at setup with "cannot set limits without
    // cgroups" — before the task command runs, so retrying without caps is
    // side-effect-safe. The outcome flags the degradation.
    let needs_limitless_retry = !use_cage && matches!(&run, Ok(Ok(out))
        if !out.status.success()
            && cgroup_limits_error(&String::from_utf8_lossy(&out.stderr)));
    if needs_limitless_retry {
        warn!(
            deployment_id = %deployment_id,
            "cgroup limits unavailable (rootless without delegation) — retrying without resource caps"
        );
        limits_applied = false;
        enforcement = "none";
        match build(false).spawn() {
            Ok(c2) => {
                run = tokio::time::timeout(timeout_dur, c2.wait_with_output()).await;
            }
            Err(e) => {
                error!(deployment_id = %deployment_id, error = %e, "Sandbox retry spawn failed");
                if let (Some(riod), Some(c)) = (&riod, &cage) {
                    let _ = riod.release(&c.allocation_id).await;
                }
                let _ = report_deployment_status(
                    &client,
                    &conductor_url,
                    &deployment_id,
                    "failed",
                    None,
                    None,
                    Some(&format!("sandbox retry spawn failed: {e}")),
                )
                .await;
                return;
            }
        }
    }

    // Release the cage on every completion path (best-effort; TTL reclaims orphans).
    let released = match (&riod, &cage) {
        (Some(riod), Some(c)) => riod.release(&c.allocation_id).await,
        _ => Ok(()),
    };
    if let Err(e) = released {
        warn!(
            deployment_id = %deployment_id,
            error = %e,
            "riod release failed — allocation expires via TTL"
        );
    }

    match run {
        Err(_elapsed) => {
            // kill_on_drop kills the client; the container may survive it.
            let _ = tokio::process::Command::new("podman")
                .args(["kill", &container_name])
                .status()
                .await;
            let _ = tokio::fs::write(
                &log_path,
                format!("timed out after {}s\n", task.timeout_seconds),
            )
            .await;
            error!(deployment_id = %deployment_id, "Sandbox timed out");
            let _ = report_deployment_status(
                &client,
                &conductor_url,
                &deployment_id,
                "timeout",
                Some(&container_name),
                None,
                Some(&format!("exceeded {}s timeout", task.timeout_seconds)),
            )
            .await;
        }
        Ok(Ok(out)) => {
            let mut log = String::from_utf8_lossy(&out.stdout).into_owned();
            log.push_str(&String::from_utf8_lossy(&out.stderr));
            let _ = tokio::fs::write(&log_path, &log).await;
            let elapsed = started.elapsed().as_secs();

            if out.status.success() {
                // Forward the sandbox's structured outcome when it wrote one.
                let mut outcome = tokio::fs::read_to_string(ws.join("outcome.json"))
                    .await
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                    .unwrap_or_else(|| {
                        serde_json::json!({ "exit_code": 0, "duration_secs": elapsed })
                    });
                // Record the enforcement source (and degradation) inside the
                // structured outcome when the sandbox wrote a JSON object.
                if let Some(obj) = outcome.as_object_mut() {
                    obj.insert(
                        "resource_enforcement".to_string(),
                        serde_json::json!(enforcement),
                    );
                    if !limits_applied {
                        obj.insert("limits_applied".to_string(), serde_json::json!(false));
                    }
                }
                info!(deployment_id = %deployment_id, elapsed_secs = elapsed, enforcement = enforcement, "Deployment completed");
                let _ = report_deployment_status(
                    &client,
                    &conductor_url,
                    &deployment_id,
                    "completed",
                    Some(&container_name),
                    Some(&outcome),
                    None,
                )
                .await;
            } else {
                let code = out.status.code().unwrap_or(-1);
                let mut error = format!(
                    "agent exited with code {code}; log tail: {}",
                    tail_chars(&log, 400)
                );
                if !limits_applied {
                    error.push_str(" [no resource enforcement applied]");
                }
                error!(deployment_id = %deployment_id, exit_code = code, "Deployment failed");
                let _ = report_deployment_status(
                    &client,
                    &conductor_url,
                    &deployment_id,
                    "failed",
                    Some(&container_name),
                    None,
                    Some(&error),
                )
                .await;
            }
        }
        Ok(Err(e)) => {
            // wait_with_output failed (rare io error on the child).
            error!(deployment_id = %deployment_id, error = %e, "Sandbox wait failed");
            let _ = report_deployment_status(
                &client,
                &conductor_url,
                &deployment_id,
                "failed",
                Some(&container_name),
                None,
                Some(&format!("sandbox execution error: {e}")),
            )
            .await;
        }
    }
}

/// Supervisor main loop (Phase B of supervisor-worker-vm orchestration):
/// 30s heartbeats carrying the model inventory, pending-deployment polling
/// with bounded concurrent Podman sandbox execution, and the same
/// ConductorPool failover/failback mechanics as worker mode. No worker
/// registration — execution arrives exclusively via deployments.
pub async fn run_supervisor(config: WorkerConfig, sup: SupervisorConfig) -> Result<()> {
    info!(
        name = %config.name,
        conductors = %config.conductor_urls.join(","),
        models = config.models.len(),
        "Starting crabjar-worker supervisor"
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let mut pool = ConductorPool::new(config.conductor_urls.clone());

    // Podman availability gates readiness: the conductor refuses to route
    // deployments to a supervisor that reports ready=false.
    let podman_ok = check_podman().await;
    if !podman_ok {
        warn!("podman not available — heartbeating ready=false and skipping deployment polling");
    }

    // Initial heartbeat — try endpoints in priority order so the supervisor
    // can start while its primary conductor is down.
    let mut established = false;
    for (idx, url) in config.conductor_urls.iter().enumerate() {
        match supervisor_heartbeat_cycle(&client, url, &config, podman_ok).await {
            Ok(()) => {
                pool.activate(idx);
                established = true;
                break;
            }
            Err(e) => warn!(
                conductor = %url,
                error = %e,
                "Supervisor heartbeat failed — trying next conductor"
            ),
        }
    }
    if !established {
        return Err(anyhow!("No conductor accepted the initial supervisor heartbeat"));
    }
    info!(
        conductor = pool.active_url(),
        models = config.models.len(),
        podman = podman_ok,
        "Supervisor heartbeat established"
    );

    let mut executions: tokio::task::JoinSet<String> = tokio::task::JoinSet::new();
    let mut in_flight: std::collections::HashSet<String> = std::collections::HashSet::new();
    let heartbeat_interval = Duration::from_secs(30);
    loop {
        tokio::time::sleep(heartbeat_interval).await;

        // Reap finished executions to free concurrency slots.
        while let Some(done) = executions.try_join_next() {
            match done {
                Ok(id) => {
                    in_flight.remove(&id);
                }
                Err(e) => warn!(error = %e, "Deployment task panicked"),
            }
        }

        // Poll for pending deployments. Best-effort: failover is driven by
        // the heartbeat below, so poll errors don't count toward the
        // threshold (a deployment lives in one conductor's DB — polling a
        // fallback conductor simply yields nothing until failback).
        if podman_ok && executions.len() < sup.max_concurrent {
            let conductor = pool.active_url().to_string();
            match poll_pending_deployments(&client, &conductor, &config.name).await {
                Ok(pending) => {
                    let slots = sup.max_concurrent - executions.len();
                    for dep in pending.into_iter().take(slots) {
                        // Skip ids already executing here (the conductor may
                        // not have reflected the 'running' status yet).
                        if !in_flight.insert(dep.id.clone()) {
                            continue;
                        }
                        info!(deployment_id = %dep.id, "Claimed pending deployment");
                        let (c, u, s) = (client.clone(), conductor.clone(), sup.clone());
                        let id = dep.id.clone();
                        executions.spawn(async move {
                            execute_deployment(c, u, dep, s).await;
                            id
                        });
                    }
                }
                Err(e) => debug!(error = %e, "Pending-deployment poll failed"),
            }
        }

        let conductor = pool.active_url().to_string();
        match supervisor_heartbeat_cycle(&client, &conductor, &config, podman_ok).await {
            Ok(()) => {
                pool.note_success();
                debug!(conductor = %conductor, "Supervisor heartbeat sent");
            }
            Err(e) if is_network_err(&e) => {
                warn!(
                    conductor = %conductor,
                    error = %e,
                    "Supervisor heartbeat failed — conductor unreachable"
                );
                pool.note_network_failure();
                if let Some(next_idx) = pool.failover_target(FAILOVER_FAILURE_THRESHOLD) {
                    let next = config.conductor_urls[next_idx].clone();
                    match supervisor_heartbeat_cycle(&client, &next, &config, podman_ok).await {
                        Ok(()) => {
                            pool.activate(next_idx);
                            warn!(
                                conductor = %next,
                                "SUPERVISOR FAILOVER — heartbeating fallback conductor"
                            );
                        }
                        Err(re) => error!(
                            conductor = %next,
                            error = %re,
                            "Supervisor failover heartbeat failed — retrying next cycle"
                        ),
                    }
                }
            }
            Err(e) => warn!(error = %e, "Supervisor heartbeat error"),
        }

        // While on a fallback endpoint, periodically probe the primary and
        // fail back when it recovers (same cadence as worker mode).
        if pool.note_poll(FAILOVER_PROBE_POLLS) {
            let primary = pool.primary_url().to_string();
            let probe = format!("{primary}/fleet/status");
            let reachable = client
                .get(&probe)
                .timeout(Duration::from_secs(5))
                .send()
                .await
                .map(|r| r.status().is_success())
                .unwrap_or(false);
            if reachable {
                match supervisor_heartbeat_cycle(&client, &primary, &config, podman_ok).await {
                    Ok(()) => {
                        pool.activate(0);
                        info!(
                            conductor = %primary,
                            "Primary conductor recovered — SUPERVISOR FAILED BACK"
                        );
                    }
                    Err(e) => warn!(
                        conductor = %primary,
                        error = %e,
                        "Supervisor failback heartbeat failed — staying on fallback"
                    ),
                }
            }
        }
    }
}

async fn register(
    client: &reqwest::Client,
    config: &WorkerConfig,
    conductor_url: &str,
) -> Result<(String, String)> {
    let url = format!("{conductor_url}/workers/register");
    let body = serde_json::json!({
        "name": config.name,
        "capabilities": config.capabilities
    });

    let resp = client.post(&url).json(&body).send().await?;
    if !resp.status().is_success() {
        return Err(anyhow!("Registration failed: {}", resp.status()));
    }

    let reg: RegisterResponse = resp.json().await?;

    match reg.status.as_str() {
        "registered" => {}
        _ => {
            return Err(anyhow!(
                "Registration failed: {} - {}",
                reg.status,
                reg.message.unwrap_or_default()
            ));
        }
    }

    let worker_id = reg
        .worker_id
        .ok_or_else(|| anyhow!("No worker_id in registration response"))?;
    let auth_token = reg
        .auth_token
        .ok_or_else(|| anyhow!("No auth_token in registration response"))?;

    Ok((worker_id, auth_token))
}

/// How often to proactively re-login. Conductor JWTs default to a 1h TTL
/// (crabjar-conductor `DEFAULT_TOKEN_TTL_SECS`); refresh at 50min by default.
/// Override with CRABJAR_WORKER_TOKEN_REFRESH_SECS (useful for tests).
fn token_refresh_interval() -> Duration {
    refresh_interval_from(
        std::env::var("CRABJAR_WORKER_TOKEN_REFRESH_SECS")
            .ok()
            .as_deref(),
    )
}

fn refresh_interval_from(raw: Option<&str>) -> Duration {
    raw.and_then(|v| v.parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map(Duration::from_secs)
        .unwrap_or(Duration::from_secs(3000))
}

/// True when the current token is missing or old enough to refresh.
async fn token_needs_refresh(state: &Arc<Mutex<WorkerState>>) -> bool {
    let s = state.lock().await;
    match s.token_issued_at {
        None => true,
        Some(issued) => issued.elapsed() >= token_refresh_interval(),
    }
}

/// Re-authenticate via the public /workers/login endpoint (refreshes the JWT
/// for an existing worker by name). Returns (worker_id, auth_token).
async fn relogin(
    client: &reqwest::Client,
    conductor_url: &str,
    name: &str,
) -> Result<(String, String)> {
    let url = format!("{conductor_url}/workers/login");
    let body = serde_json::json!({ "name": name });

    let resp = client.post(&url).json(&body).send().await?;
    if !resp.status().is_success() {
        return Err(anyhow!("Login failed: {}", resp.status()));
    }

    let reg: RegisterResponse = resp.json().await?;
    if reg.status != "authenticated" {
        return Err(anyhow!(
            "Login failed: {} - {}",
            reg.status,
            reg.message.unwrap_or_default()
        ));
    }

    let worker_id = reg
        .worker_id
        .ok_or_else(|| anyhow!("No worker_id in login response"))?;
    let auth_token = reg
        .auth_token
        .ok_or_else(|| anyhow!("No auth_token in login response"))?;

    Ok((worker_id, auth_token))
}

async fn send_heartbeat(
    client: &reqwest::Client,
    conductor_url: &str,
    worker_id: &str,
    _state: &Arc<Mutex<WorkerState>>,
) {
    let url = format!("{conductor_url}/workers/heartbeat");

    // Collect local resource snapshot to include in heartbeat
    let resources = collect_resources();

    let mut body = serde_json::json!({ "worker_id": worker_id });
    if let Some(res) = resources {
        body["resources"] = res;
    }

    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await;

    match resp {
        Ok(r) if r.status().is_success() => {
            debug!(worker_id, "Heartbeat sent successfully");
        }
        Ok(r) => {
            warn!(worker_id, status = r.status().as_u16(), "Heartbeat failed");
        }
        Err(e) => {
            warn!(worker_id, error = %e, "Heartbeat request failed");
        }
    }
}

/// Collect local system resources for the conductor to use in scheduling.
/// Returns None if resource detection fails entirely (fail-open).
fn collect_resources() -> Option<serde_json::Value> {
    let max_ram_mb = read_total_ram_mb()?;
    let available_ram_mb = read_available_ram_mb().unwrap_or(0);

    // GPU detection via nvidia-smi (best-effort)
    let (gpu_count, gpus_available) = detect_gpus();

    Some(serde_json::json!({
        "max_ram_mb": max_ram_mb,
        "available_ram_mb": available_ram_mb,
        "gpu_count": gpu_count,
        "gpus_available": gpus_available,
        "reported_at": chrono::Utc::now().to_rfc3339(),
    }))
}

/// Read total RAM in MB from /proc/meminfo (Linux).
fn read_total_ram_mb() -> Option<u64> {
    let content = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb / 1024);
        }
    }
    None
}

/// Read available RAM in MB from /proc/meminfo (Linux).
fn read_available_ram_mb() -> Option<u64> {
    let content = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemAvailable:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb / 1024);
        }
    }
    None
}

/// Detect NVIDIA GPUs via nvidia-smi. Returns (`total_count`, `available_count`).
/// Available = GPUs with < 90% memory used (rough heuristic for "in use").
fn detect_gpus() -> (u32, u32) {
    let output = match std::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return (0, 0), // No nvidia-smi or failed — no GPUs detected
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut count = 0u32;
    let mut available = 0u32;

    for line in stdout.lines() {
        let fields: Vec<&str> = line.split(',').map(str::trim).collect();
        if fields.len() >= 2
            && let (Ok(used), Ok(total)) = (fields[0].parse::<u64>(), fields[1].parse::<u64>())
        {
            count += 1;
            // GPU is "available" if using less than 90% of memory
            if total > 0 && used * 10 < total * 9 {
                available += 1;
            }
        }
    }

    (count, available)
}

async fn poll_for_tasks(
    client: &reqwest::Client,
    conductor_url: &str,
    worker_id: &str,
    state: &Arc<Mutex<WorkerState>>,
) -> Result<Option<TaskInfo>> {
    let url = format!("{conductor_url}/tasks/for-worker/{worker_id}");

    let (token, worker_name) = {
        let s = state.lock().await;
        let token = match &s.auth_token {
            Some(t) => t.clone(),
            None => return Err(anyhow!("No auth token available")),
        };
        (token, s.worker_name.clone())
    };

    let mut resp = client
        .get(&url)
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await?;

    // Reactive refresh: if the token expired between proactive cycles (or the
    // conductor restarted with a new secret), re-login once and retry.
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        warn!("Poll got 401 — re-authenticating via /workers/login");
        let (new_worker_id, new_token) = relogin(client, conductor_url, &worker_name).await?;
        if new_worker_id != worker_id {
            warn!(
                old = %worker_id,
                new = %new_worker_id,
                "Conductor issued a different worker_id on login"
            );
        }
        {
            let mut s = state.lock().await;
            s.auth_token = Some(new_token.clone());
            s.token_issued_at = Some(Instant::now());
        }
        resp = client
            .get(&url)
            .header("Authorization", format!("Bearer {new_token}"))
            .send()
            .await?;
    }

    if !resp.status().is_success() {
        return Err(anyhow!("Poll failed: {}", resp.status()));
    }

    let tasks: TasksResponse = resp.json().await?;
    Ok(tasks.tasks.into_iter().next())
}

async fn execute_task(command: &str) -> TaskResult {
    info!(command, "Executing task");
    let start = Instant::now();

    let output = Command::new("sh")
        .arg("-c")
        .arg(command)
        .output()
        .expect("Failed to execute command");

    let elapsed = start.elapsed();
    info!(elapsed_ms = elapsed.as_millis(), "Task execution finished");

    TaskResult {
        exit_code: i32::from(!output.status.success()),
        output: Some(String::from_utf8_lossy(&output.stdout).to_string()),
    }
}

async fn report_result(
    client: &reqwest::Client,
    conductor_url: &str,
    task_id: &str,
    status: &str,
    result: Option<&str>,
    state: &Arc<Mutex<WorkerState>>,
) -> Result<()> {
    let url = format!("{conductor_url}/tasks/{task_id}/result");
    let body = ReportBody { status, result };

    let (token, worker_name) = {
        let s = state.lock().await;
        let token = match &s.auth_token {
            Some(t) => t.clone(),
            None => return Err(anyhow!("No auth token available")),
        };
        (token, s.worker_name.clone())
    };

    let mut resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .json(&body)
        .send()
        .await?;

    // Reactive refresh: re-login once on 401 and retry (see poll_for_tasks).
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        warn!("Report got 401 — re-authenticating via /workers/login");
        let (_new_worker_id, new_token) = relogin(client, conductor_url, &worker_name).await?;
        {
            let mut s = state.lock().await;
            s.auth_token = Some(new_token.clone());
            s.token_issued_at = Some(Instant::now());
        }
        resp = client
            .post(&url)
            .header("Authorization", format!("Bearer {new_token}"))
            .json(&body)
            .send()
            .await?;
    }

    if !resp.status().is_success() {
        return Err(anyhow!("Report failed: {}", resp.status()));
    }

    // Check for token refresh (trust level change)
    let text = resp.text().await.unwrap_or_default();
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(new_token) = parsed["auth_token"].as_str()
    {
        {
            let mut s = state.lock().await;
            s.auth_token = Some(new_token.to_string());
            s.token_issued_at = Some(Instant::now());
        }
        info!("Auth token refreshed after task completion");
    }

    Ok(())
}

struct TaskResult {
    #[allow(dead_code)]
    exit_code: i32,
    output: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_interval_from_env_parsing() {
        assert_eq!(refresh_interval_from(Some("120")), Duration::from_secs(120));
        // Missing / unparseable / zero → safe default (50min < 1h conductor TTL)
        assert_eq!(refresh_interval_from(None), Duration::from_secs(3000));
        assert_eq!(
            refresh_interval_from(Some("garbage")),
            Duration::from_secs(3000)
        );
        assert_eq!(refresh_interval_from(Some("0")), Duration::from_secs(3000));
    }

    #[test]
    fn config_defaults() {
        let config = WorkerConfig::default();
        assert!(!config.name.is_empty());
    }

    #[test]
    fn read_total_ram_mb_returns_sane_value() {
        let mb = read_total_ram_mb().expect("should read /proc/meminfo on Linux");
        // Any real machine has at least 128MB
        assert!(mb >= 128, "Expected at least 128MB RAM, got {mb}MB");
    }

    #[test]
    fn available_ram_leq_total_ram() {
        let total = read_total_ram_mb().expect("should read total RAM");
        let available = read_available_ram_mb();
        if let Some(available) = available {
            assert!(
                available <= total,
                "Available ({available}MB) should be <= total ({total}MB)"
            );
        }
    }

    #[test]
    fn detect_gpus_returns_non_negative() {
        let (count, available) = detect_gpus();
        assert!(available <= count, "Available GPUs should not exceed total");
    }

    #[test]
    fn collect_resources_produces_valid_json() {
        let res = collect_resources();
        if let Some(json) = res {
            // Verify all required fields are present and have correct types
            assert!(json["max_ram_mb"].is_u64());
            assert!(json["available_ram_mb"].is_u64());
            assert!(json["gpu_count"].is_u64());
            assert!(json["gpus_available"].is_u64());
            assert!(json["reported_at"].is_string());

            // Verify it can be deserialized into the conductor's WorkerResources shape
            #[derive(serde::Deserialize)]
            #[allow(dead_code)]
            struct Expected {
                max_ram_mb: u64,
                available_ram_mb: u64,
                gpu_count: u32,
                gpus_available: u32,
                reported_at: String,
            }
            let parsed: Expected =
                serde_json::from_value(json).expect("valid WorkerResources JSON");
            assert!(parsed.max_ram_mb > 0);
        }
    }

    #[test]
    fn parse_conductor_list_splits_trims_and_drops_empties() {
        assert_eq!(
            parse_conductor_list(" http://a:8091 , http://b:8091 ,, "),
            vec!["http://a:8091".to_string(), "http://b:8091".to_string()]
        );
        assert_eq!(
            parse_conductor_list("http://only:8091"),
            vec!["http://only:8091".to_string()]
        );
        assert!(parse_conductor_list(" , ").is_empty());
    }

    #[test]
    fn parse_models_list_handles_name_url_pairs_and_skips_malformed() {
        let models = parse_models_list(
            " strata-qwen4=http://127.0.0.1:8090 , coder-1.5b=http://127.0.0.1:8081 , bad-entry , =http://x , nope= ",
        );
        assert_eq!(
            models,
            vec![
                ModelSpec {
                    name: "strata-qwen4".into(),
                    url: "http://127.0.0.1:8090".into(),
                },
                ModelSpec {
                    name: "coder-1.5b".into(),
                    url: "http://127.0.0.1:8081".into(),
                },
            ]
        );
        assert!(parse_models_list("").is_empty());
    }

    #[test]
    fn deployment_task_parses_conductor_spec_subset() {
        let raw: serde_json::Value = serde_json::from_str(
            r#"{
                "id": "t1", "title": "x", "repo": "pesti",
                "context": {"description": "d"},
                "outcome": {"definition_of_done": "done"},
                "resources": {"cpu": 4, "memory_mb": 8192, "gpu": false, "network": true},
                "timeout_seconds": 600,
                "image": "rust:slim",
                "command": "cargo test"
            }"#,
        )
        .unwrap();
        let t: DeploymentTask = serde_json::from_value(raw).unwrap();
        assert_eq!(t.id, "t1");
        assert_eq!(t.repo, "pesti");
        assert_eq!(t.resources.cpu, 4);
        assert_eq!(t.resources.memory_mb, 8192);
        assert_eq!(t.timeout_seconds, 600);
        assert_eq!(t.image.as_deref(), Some("rust:slim"));
        assert_eq!(t.command.as_deref(), Some("cargo test"));
    }

    #[test]
    fn deployment_task_defaults_when_optional_fields_missing() {
        let t: DeploymentTask =
            serde_json::from_value(serde_json::json!({"id": "t2"})).unwrap();
        assert_eq!(t.resources.cpu, 2);
        assert_eq!(t.resources.memory_mb, 4096);
        assert_eq!(t.timeout_seconds, 3600);
        assert!(t.image.is_none());
        assert!(t.command.is_none());
        assert!(t.repo.is_empty());
    }

    #[test]
    fn pending_deployments_parse_conductor_response_shape() {
        let resp: serde_json::Value = serde_json::from_str(
            r#"{"status":"ok","supervisor_id":"ftw3","pending":[
                {"id":"d1","task_spec":{"id":"t1","repo":"crabjar"},"created_at":"2026-12-24T00:00:00Z"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(resp["status"], serde_json::json!("ok"));
        let pending: Vec<PendingDeployment> =
            serde_json::from_value(resp["pending"].clone()).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "d1");
        assert_eq!(pending[0].task_spec["repo"], serde_json::json!("crabjar"));
    }

    #[test]
    fn tail_chars_keeps_last_n() {
        assert_eq!(tail_chars("hello", 10), "hello");
        assert_eq!(tail_chars("hello world", 5), "world");
    }

    #[test]
    fn cgroup_limits_error_detects_rootless_delegation_failure() {
        assert!(cgroup_limits_error(
            "Error: crun: cannot set limits without cgroups: create `/sys/fs/cgroup/abc`: Permission denied"
        ));
        assert!(!cgroup_limits_error("Error: container not found"));
        assert!(!cgroup_limits_error(""));
    }

    fn riod_test_socket(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("riod-test-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("riod.sock");
        let _ = std::fs::remove_file(&sock);
        sock
    }

    #[tokio::test]
    async fn riod_client_parses_allocate_envelope() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let sock = riod_test_socket("ok");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = conn.read(&mut buf).await.unwrap();
            let req: serde_json::Value = serde_json::from_slice(&buf[..n]).unwrap();
            assert_eq!(req["method"], "resources.allocate");
            assert_eq!(req["params"]["client_id"], "test-client");
            assert_eq!(req["params"]["gpus"], serde_json::json!([]));
            let resp = serde_json::json!({
                "jsonrpc": "2.0", "id": 1,
                "result": {"success": true, "data": {
                    "allocation": {"id": "alloc-0x42", "cgroup_path": "/sys/fs/cgroup/riod/alloc-0x42"},
                    "message": "ok"
                }}
            });
            conn.write_all(resp.to_string().as_bytes()).await.unwrap();
            conn.write_all(b"\n").await.unwrap();
            // conn drops here → EOF ends the client's read_to_string.
        });

        let client = RiodClient::new(sock.clone(), "test-client".to_string());
        let cage = client.allocate(512, 2, 120).await.unwrap();
        assert_eq!(cage.allocation_id, "alloc-0x42");
        server.await.unwrap();
        std::fs::remove_file(&sock).ok();
    }

    #[tokio::test]
    async fn riod_client_surfaces_rejection() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let sock = riod_test_socket("err");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = conn.read(&mut buf).await.unwrap();
            let _: serde_json::Value = serde_json::from_slice(&buf[..n]).unwrap();
            let resp = serde_json::json!({
                "jsonrpc": "2.0", "id": 1,
                "result": {"success": false, "data": {"error": "allocation failed: insufficient RAM"}}
            });
            conn.write_all(resp.to_string().as_bytes()).await.unwrap();
            conn.write_all(b"\n").await.unwrap();
        });

        let client = RiodClient::new(sock.clone(), "test-client".to_string());
        let err = client.allocate(999_999, 1, 60).await.unwrap_err();
        assert!(err.to_string().contains("insufficient RAM"), "got: {err}");
        server.await.unwrap();
        std::fs::remove_file(&sock).ok();
    }

    #[tokio::test]
    async fn riod_client_rejects_allocation_without_cgroup_enforcement() {
        // Daemon running without --cgroups returns cgroup_path: null — the
        // client must release the grant and error so the caller can fall back.
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let sock = riod_test_socket("nullcg");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            // Two calls expected: allocate (null cgroup_path) then release.
            for expected_method in ["resources.allocate", "resources.release"] {
                let (mut conn, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let n = conn.read(&mut buf).await.unwrap();
                let req: serde_json::Value = serde_json::from_slice(&buf[..n]).unwrap();
                assert_eq!(req["method"], expected_method);
                let resp = serde_json::json!({
                    "jsonrpc": "2.0", "id": 1,
                    "result": {"success": true, "data": {
                        "allocation": {"id": "alloc-0x99", "cgroup_path": null}
                    }}
                });
                conn.write_all(resp.to_string().as_bytes()).await.unwrap();
                conn.write_all(b"\n").await.unwrap();
            }
        });

        let client = RiodClient::new(sock.clone(), "test-client".to_string());
        let err = client.allocate(512, 1, 60).await.unwrap_err();
        assert!(err.to_string().contains("--cgroups"), "got: {err}");
        server.await.unwrap();
        std::fs::remove_file(&sock).ok();
    }

    #[test]
    fn pool_failover_advances_only_after_threshold_and_success() {
        let mut p = ConductorPool::new(vec!["a".into(), "b".into(), "c".into()]);
        assert_eq!(p.active_url(), "a");
        assert!(!p.is_fallback());

        // One failure is below threshold — stay put.
        p.note_network_failure();
        assert_eq!(p.failover_target(2), None);

        // Second consecutive failure → next endpoint is the target.
        p.note_network_failure();
        assert_eq!(p.failover_target(2), Some(1));

        // A success resets the streak (flaky conductor doesn't bounce us).
        p.note_success();
        assert_eq!(p.failover_target(2), None);

        // Fail over for real: activate only after successful registration.
        p.note_network_failure();
        p.note_network_failure();
        assert_eq!(p.failover_target(2), Some(1));
        p.activate(1);
        assert_eq!(p.active_url(), "b");
        assert!(p.is_fallback());

        // Walk to the last endpoint, then exhaustion keeps us there.
        p.note_network_failure();
        p.note_network_failure();
        assert_eq!(p.failover_target(2), Some(2));
        p.activate(2);
        p.note_network_failure();
        p.note_network_failure();
        assert_eq!(p.failover_target(2), None);
        assert_eq!(p.active_url(), "c");
    }

    #[test]
    fn pool_probes_primary_only_while_on_fallback() {
        let mut p = ConductorPool::new(vec!["a".into(), "b".into()]);

        // On the primary: never probe-due, no matter how many polls.
        for _ in 0..10 {
            assert!(!p.note_poll(3));
        }

        // On a fallback: probe every `probe_interval` polls, counter resets
        // when a probe fires.
        p.activate(1);
        assert!(!p.note_poll(3)); // 1
        assert!(!p.note_poll(3)); // 2
        assert!(p.note_poll(3));  // 3 → due, resets
        assert!(!p.note_poll(3)); // 1 again
        assert!(!p.note_poll(3)); // 2
        assert!(p.note_poll(3));  // due again

        // Back on the primary: probes stop.
        p.activate(0);
        for _ in 0..10 {
            assert!(!p.note_poll(3));
        }
    }
}
