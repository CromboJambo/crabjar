//! Crabjar Worker Agent
//!
//! Lightweight agent that registers with crabjar-conductor, polls for tasks,
//! executes them locally, and reports results.

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use std::env;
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
        "ready": true,
        "health": {
            "host": config.name,
            "worker_version": env!("CARGO_PKG_VERSION"),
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

/// Supervisor main loop (Phase A of supervisor-worker-vm orchestration):
/// periodic heartbeats carrying the local model inventory, with the same
/// ConductorPool failover/failback mechanics as worker mode. No worker
/// registration or task polling — execution arrives via deployments later
/// (SUPERVISOR-DEPLOYMENT-READINESS Phase B).
pub async fn run_supervisor(config: WorkerConfig) -> Result<()> {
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

    // Initial heartbeat — try endpoints in priority order so the supervisor
    // can start while its primary conductor is down.
    let mut established = false;
    for (idx, url) in config.conductor_urls.iter().enumerate() {
        match supervisor_heartbeat_cycle(&client, url, &config).await {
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
        "Supervisor heartbeat established"
    );

    let heartbeat_interval = Duration::from_secs(30);
    loop {
        tokio::time::sleep(heartbeat_interval).await;
        let conductor = pool.active_url().to_string();
        match supervisor_heartbeat_cycle(&client, &conductor, &config).await {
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
                    match supervisor_heartbeat_cycle(&client, &next, &config).await {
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
                match supervisor_heartbeat_cycle(&client, &primary, &config).await {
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
