//! MCP server exposing the typestate lifecycle as tools over stdio.
//!
//! External agents launch this as a subprocess and drive the lifecycle:
//! Idle → Planning → Executing → Verifying → Done

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rmcp::{
    ErrorData, RoleServer,
    handler::server::ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, ContentBlock, Implementation, InitializeResult,
        ListToolsResult, ServerCapabilities, Tool as McpTool,
    },
    service::{RequestContext, serve_server},
    transport::stdio,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::typestate::{
    ActionSpec, AgentContext, DoneSession, ExecutionResult, FinalOutcome, Goal, IdleSession,
    PlanStep, RejectionReason,
};

/// Runtime session state shared across MCP tool invocations.
#[derive(Debug)]
pub struct OrchestratorMcpServer {
    session: Arc<Mutex<Option<SessionState>>>,
    snapshot_path: PathBuf,
}

/// Serializable snapshot of a session for persistence across restarts.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct SessionSnapshot {
    state: String,
    goal: Option<String>,
    steps: Vec<StepSnapshot>,
    completed_results: Vec<ResultSnapshot>,
    summary: Option<String>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct StepSnapshot {
    description: String,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct ResultSnapshot {
    action_id: String,
    success: bool,
    output: String,
}

/// Returns the path where session snapshots are stored.
fn dirs_cache() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    let dir = PathBuf::from(home)
        .join(".cache")
        .join("crabjar")
        .join("orchestrator");
    if !dir.exists() {
        let _ = fs::create_dir_all(&dir);
    }
    dir.join("session_snapshot.json")
}

impl OrchestratorMcpServer {
    pub fn new() -> Self {
        let snapshot_path = dirs_cache();
        Self {
            session: Arc::new(Mutex::new(None)),
            snapshot_path,
        }
    }
}

/// Runtime state wrapper for the typestate lifecycle.
///
/// The typestate pattern uses compile-time types for states, but MCP needs to
/// hold session state across separate tool calls at runtime. This enum bridges
/// that gap by boxing each concrete session type.
#[derive(Debug)]
pub enum SessionState {
    #[allow(dead_code)] // typestate bridge: sessions currently start at Planning
    Idle(IdleSession),
    Planning(crate::typestate::PlanningSession),
    Executing(crate::typestate::ExecutingSession),
    Verifying(crate::typestate::VerifyingSession),
    Done(DoneSession),
}

impl SessionState {
    pub fn state_name(&self) -> &'static str {
        match self {
            Self::Idle(_) => "idle",
            Self::Planning(_) => "planning",
            Self::Executing(_) => "executing",
            Self::Verifying(_) => "verifying",
            Self::Done(_) => "done",
        }
    }

    pub fn completed_steps(&self) -> usize {
        match self {
            Self::Executing(e) => e.completed_results.len(),
            Self::Verifying(v) => v.results.len(),
            Self::Done(d) => d.core.history.len(),
            _ => 0,
        }
    }

    pub fn total_steps(&self) -> usize {
        match self {
            Self::Planning(p) => p.plan.steps().len(),
            Self::Executing(e) => e.committed_plan.steps.len(),
            Self::Verifying(v) => v.results.len(),
            Self::Done(d) => d.core.history.len(),
            _ => 0,
        }
    }

    pub fn goal_description(&self) -> Option<&str> {
        match self {
            Self::Planning(p) => Some(p.plan.goal_summary()),
            Self::Executing(e) => Some(&e.committed_plan.goal.summary),
            Self::Verifying(v) => v.core.goal.as_ref().map(|g| g.summary.as_str()),
            Self::Done(d) => d.core.goal.as_ref().map(|g| g.summary.as_str()),
            Self::Idle(_) => None,
        }
    }

    pub fn step_statuses(&self) -> Vec<Value> {
        match self {
            Self::Planning(p) => p
                .plan
                .steps()
                .iter()
                .map(|s| json!({ "description": s.description, "status": "planned" }))
                .collect(),
            Self::Executing(e) => {
                let completed = e.completed_results.len();
                e.committed_plan
                    .steps
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        let status = if i < completed {
                            "completed"
                        } else {
                            "pending"
                        };
                        json!({ "description": s.description, "status": status })
                    })
                    .collect()
            }
            Self::Verifying(v) => v
                .results
                .iter()
                .map(|r| {
                    let status = if r.success { "completed" } else { "failed" };
                    json!({ "description": r.action_id.to_string(), "status": status })
                })
                .collect(),
            Self::Done(d) => vec![json!({
                "status": "done",
                "outcome": format!("{}: {}", d.outcome.status, d.outcome.summary)
            })],
            Self::Idle(_) => Vec::new(),
        }
    }

    pub fn to_status_json(&self) -> Value {
        json!({
            "state": self.state_name(),
            "goal": self.goal_description(),
            "completed_steps": self.completed_steps(),
            "total_steps": self.total_steps(),
            "steps": self.step_statuses(),
        })
    }
}

impl Default for OrchestratorMcpServer {
    fn default() -> Self {
        Self::new()
    }
}

/// Convert a JSON Value (expected to be an object) into Arc<JsonObject> for tool schemas.
fn schema(v: Value) -> Arc<Map<String, Value>> {
    Arc::new(
        v.as_object()
            .expect("tool schema must be a JSON object")
            .clone(),
    )
}

fn text_response(text: impl Into<String>) -> CallToolResponse {
    rmcp::model::CallToolResult::success(vec![ContentBlock::text(text.into())]).into()
}

fn error_response(error: impl Into<String>) -> Result<CallToolResponse, ErrorData> {
    Ok(rmcp::model::CallToolResult::error(vec![ContentBlock::text(error.into())]).into())
}

impl OrchestratorMcpServer {
    /// Saves the current session state to disk.
    fn save_snapshot(&self) {
        let guard = match self.session.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let Some(state) = &*guard else { return };

        let snapshot = match state {
            SessionState::Idle(_) => return, // Don't persist idle state
            SessionState::Planning(p) => SessionSnapshot {
                state: "planning".into(),
                goal: p.core.goal.as_ref().map(|g| g.summary.clone()),
                steps: p
                    .plan
                    .steps()
                    .iter()
                    .map(|s| StepSnapshot {
                        description: s.description.clone(),
                    })
                    .collect(),
                completed_results: vec![],
                summary: None,
            },
            SessionState::Executing(e) => SessionSnapshot {
                state: "executing".into(),
                goal: Some(e.committed_plan.goal.summary.clone()),
                steps: e
                    .committed_plan
                    .steps
                    .iter()
                    .map(|s| StepSnapshot {
                        description: s.description.clone(),
                    })
                    .collect(),
                completed_results: e
                    .completed_results
                    .iter()
                    .map(|r| ResultSnapshot {
                        action_id: r.action_id.to_string(),
                        success: r.success,
                        output: r.output.clone(),
                    })
                    .collect(),
                summary: None,
            },
            SessionState::Verifying(v) => SessionSnapshot {
                state: "verifying".into(),
                goal: v.core.goal.as_ref().map(|g| g.summary.clone()),
                steps: vec![],
                completed_results: v
                    .results
                    .iter()
                    .map(|r| ResultSnapshot {
                        action_id: r.action_id.to_string(),
                        success: r.success,
                        output: r.output.clone(),
                    })
                    .collect(),
                summary: None,
            },
            SessionState::Done(d) => SessionSnapshot {
                state: "done".into(),
                goal: d.core.goal.as_ref().map(|g| g.summary.clone()),
                steps: vec![],
                completed_results: vec![],
                summary: Some(d.outcome.summary.clone()),
            },
        };

        if let Ok(json) = serde_json::to_string_pretty(&snapshot) {
            let _ = fs::write(&self.snapshot_path, json);
        }
    }

    /// Loads a session snapshot from disk and reconstructs the state.
    fn load_snapshot(&mut self) -> bool {
        if !self.snapshot_path.exists() {
            return false;
        }
        let Ok(content) = fs::read_to_string(&self.snapshot_path) else {
            return false;
        };
        let Ok(snapshot): Result<SessionSnapshot, _> = serde_json::from_str(&content) else {
            return false;
        };

        // Don't restore done sessions — start fresh
        if snapshot.state == "done" || snapshot.state == "idle" {
            return false;
        }
        let Some(goal_summary) = &snapshot.goal else {
            return false;
        };

        let workspace = std::env::current_dir()
            .unwrap_or_else(|_| ".".into())
            .to_string_lossy()
            .to_string();
        let context = AgentContext::new(workspace);
        let goal = Goal::new(goal_summary);

        match snapshot.state.as_str() {
            "planning" => {
                let idle = IdleSession::new(context);
                let mut state = match idle.plan(goal) {
                    Ok(p) => SessionState::Planning(p),
                    Err(_) => return false,
                };
                if let SessionState::Planning(ref mut p) = state {
                    for step in &snapshot.steps {
                        p.add_step(PlanStep::new(
                            step.description.clone(),
                            ActionSpec::new("step", json!({})),
                        ));
                    }
                }
                *self.session.lock().unwrap() = Some(state);
                true
            }
            "executing" => {
                let idle = IdleSession::new(context);
                let mut planning = match idle.plan(goal) {
                    Ok(p) => p,
                    Err(_) => return false,
                };
                for step in &snapshot.steps {
                    planning.add_step(PlanStep::new(
                        step.description.clone(),
                        ActionSpec::new("step", json!({})),
                    ));
                }
                planning.mark_plan_complete();
                let mut executing = match planning.commit_plan() {
                    Ok(e) => e,
                    Err(_) => return false,
                };
                for r in &snapshot.completed_results {
                    if let Ok(id) = uuid::Uuid::parse_str(&r.action_id) {
                        let result = if r.success {
                            ExecutionResult::success(id, &r.output)
                        } else {
                            ExecutionResult::failure(id, &r.output)
                        };
                        executing.record_result(result);
                    }
                }
                *self.session.lock().unwrap() = Some(SessionState::Executing(executing));
                true
            }
            _ => false,
        }
    }
}

impl ServerHandler for OrchestratorMcpServer {
    fn get_info(&self) -> InitializeResult {
        let capabilities = ServerCapabilities::builder().enable_tools().build();
        InitializeResult::new(capabilities)
            .with_instructions(
                "Orchestrator lifecycle MCP server. Drive the typestate lifecycle: \
                 init_session → add_plan_step → commit_plan → execute_action → complete_actions \
                 → verify_accept/verify_reject.",
            )
            .with_server_info(Implementation::new(
                "crabjar-orchestrator",
                env!("CARGO_PKG_VERSION"),
            ))
    }

    fn list_tools(
        &self,
        _: Option<rmcp::model::PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListToolsResult, ErrorData>> + '_ {
        std::future::ready(self.build_tool_list())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = &request.arguments;

        match &*request.name {
            "init_session" => self.handle_init_session(args),
            "add_plan_step" => self.handle_add_plan_step(args),
            "commit_plan" => self.handle_commit_plan(),
            "execute_action" => self.handle_execute_action(args),
            "complete_actions" => self.handle_complete_actions(),
            "verify_accept" => self.handle_verify_accept(args),
            "verify_reject" => self.handle_verify_reject(args),
            "get_status" => self.handle_get_status(),
            _ => error_response(format!("Unknown tool: {}", request.name)),
        }
    }
}

impl OrchestratorMcpServer {
    fn build_tool_list(&self) -> Result<ListToolsResult, ErrorData> {
        let tools = vec![
            McpTool::new(
                "init_session",
                "Start a new orchestration session with a goal. Transitions Idle → Planning.",
                schema(json!({
                    "type": "object",
                    "properties": {
                        "goal": { "type": "string", "description": "The goal to achieve" }
                    },
                    "required": ["goal"]
                })),
            ),
            McpTool::new(
                "add_plan_step",
                "Add a step to the current plan. Only valid in Planning state.",
                schema(json!({
                    "type": "object",
                    "properties": {
                        "description": { "type": "string", "description": "Description of the step" }
                    },
                    "required": ["description"]
                })),
            ),
            McpTool::new(
                "commit_plan",
                "Commit the plan and transition to Executing state.",
                schema(json!({
                    "type": "object",
                    "properties": {},
                    "required": []
                })),
            ),
            McpTool::new(
                "execute_action",
                "Record the result of executing an action. Only valid in Executing state.",
                schema(json!({
                    "type": "object",
                    "properties": {
                        "action_id": { "type": "string", "description": "ID of the action that was executed (UUID). Auto-generated if omitted." },
                        "success": { "type": "boolean", "description": "Whether the action succeeded" },
                        "output": { "type": "string", "description": "Output from the action" }
                    },
                    "required": ["success"]
                })),
            ),
            McpTool::new(
                "complete_actions",
                "Mark all actions as complete and transition to Verifying state.",
                schema(json!({
                    "type": "object",
                    "properties": {},
                    "required": []
                })),
            ),
            McpTool::new(
                "verify_accept",
                "Accept verification and complete the session. Transitions Verifying → Done.",
                schema(json!({
                    "type": "object",
                    "properties": {
                        "summary": { "type": "string", "description": "Summary of what was accomplished" }
                    },
                    "required": ["summary"]
                })),
            ),
            McpTool::new(
                "verify_reject",
                "Reject verification and return to Planning for re-planning.",
                schema(json!({
                    "type": "object",
                    "properties": {
                        "reason": { "type": "string", "description": "Why verification failed" }
                    },
                    "required": ["reason"]
                })),
            ),
            McpTool::new(
                "get_status",
                "Get the current state of the orchestration session.",
                schema(json!({
                    "type": "object",
                    "properties": {},
                    "required": []
                })),
            ),
        ];

        Ok(ListToolsResult::with_all_items(tools))
    }

    fn handle_init_session(
        &self,
        args: &Option<Map<String, Value>>,
    ) -> Result<CallToolResponse, ErrorData> {
        let goal_str = args
            .as_ref()
            .and_then(|a| a.get("goal"))
            .and_then(|g| g.as_str())
            .ok_or_else(|| ErrorData::invalid_params("Missing 'goal' argument", None))?;

        let goal = Goal::new(goal_str.to_string());

        let context = AgentContext::new(
            std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".to_string()),
        );
        let idle = IdleSession::new(context);
        match idle.plan(goal) {
            Ok(planning) => {
                *self.session.lock().unwrap() = Some(SessionState::Planning(planning));
                self.save_snapshot();
                Ok(text_response(format!(
                    "Session initialized. State: planning. Goal: {}",
                    goal_str
                )))
            }
            Err(e) => error_response(format!("Failed to start planning: {}", e)),
        }
    }

    fn handle_add_plan_step(
        &self,
        args: &Option<Map<String, Value>>,
    ) -> Result<CallToolResponse, ErrorData> {
        let desc = args
            .as_ref()
            .and_then(|a| a.get("description"))
            .and_then(|d| d.as_str())
            .ok_or_else(|| ErrorData::invalid_params("Missing 'description' argument", None))?;

        let mut guard = self.session.lock().unwrap();
        match guard.take() {
            Some(SessionState::Planning(mut p)) => {
                let step = PlanStep::new(desc.to_string(), ActionSpec::new("step", json!({})));
                p.add_step(step);
                let count = p.plan.steps().len();
                *guard = Some(SessionState::Planning(p));
                drop(guard);
                self.save_snapshot();
                Ok(text_response(format!(
                    "Step added. Plan now has {} steps.",
                    count
                )))
            }
            Some(other) => {
                let state_name = other.state_name();
                *guard = Some(other);
                error_response(format!(
                    "Can only add steps in Planning state, current: {}",
                    state_name
                ))
            }
            None => error_response("No active session. Call init_session first."),
        }
    }

    fn handle_commit_plan(&self) -> Result<CallToolResponse, ErrorData> {
        let mut guard = self.session.lock().unwrap();
        match guard.take() {
            Some(SessionState::Planning(mut p)) => {
                p.mark_plan_complete();
                match p.commit_plan() {
                    Ok(executing) => {
                        let count = executing.committed_plan.steps.len();
                        *guard = Some(SessionState::Executing(executing));
                        drop(guard);
                        self.save_snapshot();
                        Ok(text_response(format!(
                            "Plan committed with {} steps. State: executing.",
                            count
                        )))
                    }
                    Err(e) => error_response(format!("Failed to commit plan: {}", e)),
                }
            }
            Some(other) => {
                let state_name = other.state_name();
                *guard = Some(other);
                error_response(format!(
                    "Can only commit in Planning state, current: {}",
                    state_name
                ))
            }
            None => error_response("No active session. Call init_session first."),
        }
    }

    fn handle_execute_action(
        &self,
        args: &Option<Map<String, Value>>,
    ) -> Result<CallToolResponse, ErrorData> {
        let success = args
            .as_ref()
            .and_then(|a| a.get("success"))
            .and_then(|v| v.as_bool())
            .ok_or_else(|| ErrorData::invalid_params("Missing 'success' argument", None))?;

        // Auto-generate action_id if not provided
        let action_id = args
            .as_ref()
            .and_then(|a| a.get("action_id"))
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<Uuid>().ok())
            .unwrap_or_else(Uuid::new_v4);

        let output = args
            .as_ref()
            .and_then(|a| a.get("output"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let result = if success {
            ExecutionResult::success(action_id, output)
        } else {
            ExecutionResult::failure(action_id, output)
        };

        let mut guard = self.session.lock().unwrap();
        match guard.take() {
            Some(SessionState::Executing(mut e)) => {
                e.record_result(result);
                let completed = e.completed_results.len();
                let total = e.committed_plan.steps.len();
                *guard = Some(SessionState::Executing(e));
                drop(guard);
                self.save_snapshot();
                Ok(text_response(format!(
                    "Action {} recorded. {} of {} steps completed.",
                    action_id, completed, total
                )))
            }
            Some(other) => {
                let state_name = other.state_name();
                *guard = Some(other);
                error_response(format!(
                    "Can only execute in Executing state, current: {}",
                    state_name
                ))
            }
            None => error_response("No active session. Call init_session first."),
        }
    }

    fn handle_complete_actions(&self) -> Result<CallToolResponse, ErrorData> {
        let mut guard = self.session.lock().unwrap();
        match guard.take() {
            Some(SessionState::Executing(e)) => {
                let verifying = e.complete_actions();
                let count = verifying.results.len();
                *guard = Some(SessionState::Verifying(verifying));
                drop(guard);
                self.save_snapshot();
                Ok(text_response(format!(
                    "All actions complete. State: verifying. {} results recorded.",
                    count
                )))
            }
            Some(other) => {
                let state_name = other.state_name();
                *guard = Some(other);
                error_response(format!(
                    "Can only complete in Executing state, current: {}",
                    state_name
                ))
            }
            None => error_response("No active session. Call init_session first."),
        }
    }

    fn handle_verify_accept(
        &self,
        args: &Option<Map<String, Value>>,
    ) -> Result<CallToolResponse, ErrorData> {
        let summary = args
            .as_ref()
            .and_then(|a| a.get("summary"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| ErrorData::invalid_params("Missing 'summary' argument", None))?;

        let mut guard = self.session.lock().unwrap();
        match guard.take() {
            Some(SessionState::Verifying(v)) => {
                let outcome = FinalOutcome::success(summary.to_string());
                let done = v.accept(outcome);
                *guard = Some(SessionState::Done(done));
                drop(guard);
                self.save_snapshot();
                Ok(text_response(format!(
                    "Session completed successfully. State: done. Summary: {}",
                    summary
                )))
            }
            Some(other) => {
                let state_name = other.state_name();
                *guard = Some(other);
                error_response(format!(
                    "Can only verify in Verifying state, current: {}",
                    state_name
                ))
            }
            None => error_response("No active session. Call init_session first."),
        }
    }

    fn handle_verify_reject(
        &self,
        args: &Option<Map<String, Value>>,
    ) -> Result<CallToolResponse, ErrorData> {
        let reason = args
            .as_ref()
            .and_then(|a| a.get("reason"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| ErrorData::invalid_params("Missing 'reason' argument", None))?;

        let mut guard = self.session.lock().unwrap();
        match guard.take() {
            Some(SessionState::Verifying(v)) => {
                let rejection = RejectionReason {
                    description: reason.to_string(),
                    failed_checks: Vec::new(),
                };
                let planning = v.reject(rejection);
                *guard = Some(SessionState::Planning(planning));
                drop(guard);
                self.save_snapshot();
                Ok(text_response(format!(
                    "Verification rejected: {}. State: planning (re-plan).",
                    reason
                )))
            }
            Some(other) => {
                let state_name = other.state_name();
                *guard = Some(other);
                error_response(format!(
                    "Can only verify in Verifying state, current: {}",
                    state_name
                ))
            }
            None => error_response("No active session. Call init_session first."),
        }
    }

    fn handle_get_status(&self) -> Result<CallToolResponse, ErrorData> {
        let guard = self.session.lock().unwrap();
        match guard.as_ref() {
            Some(state) => Ok(text_response(
                serde_json::to_string_pretty(&state.to_status_json()).unwrap_or_default(),
            )),
            None => Ok(text_response(
                json!({ "state": "none", "message": "No active session" }).to_string(),
            )),
        }
    }
}

/// Run the MCP server over stdio transport.
pub async fn run_stdio_server() -> Result<(), Box<dyn std::error::Error>> {
    let mut server = OrchestratorMcpServer::new();
    if server.load_snapshot() {
        eprintln!("[orchestrator] Restored session from snapshot");
    }
    let (stdin, stdout) = stdio();
    let running = serve_server(server, (stdin, stdout)).await?;
    // Hold the RunningService alive and wait for the transport to close.
    running.waiting().await?;
    Ok(())
}
