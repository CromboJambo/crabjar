//! Typestate-based agent lifecycle management.
//!
//! Each lifecycle state is a distinct type. Transitions are methods that consume
//! the current state and produce the next. Invalid transitions are compile errors,
//! not runtime failures — you can't call `execute_action` on an `IdleSession`
//! because the method simply doesn't exist on that type.
//!
//! This is Phase 1 of the TYPESTATE-AGENT-LIFECYCLE-SPEC: parallel types with
//! transition methods. No behavior change to existing code yet — this module
//! defines the foundation for later integration.

// Spec-driven module: many items are defined for Phase 2+ transitions that aren't
// wired into handle_run yet. Suppress dead_code until all lifecycle paths are used.
#![allow(dead_code)]

use chrono::{DateTime, Utc};
use std::fmt;
use thiserror::Error;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Core supporting types
// ---------------------------------------------------------------------------

/// The goal an agent is working toward.
#[derive(Debug, Clone)]
pub struct Goal {
    /// Human-readable summary of the goal.
    pub summary: String,
    /// Optional structured criteria for success.
    pub acceptance_criteria: Vec<String>,
}

impl Goal {
    pub fn new(summary: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            acceptance_criteria: vec![],
        }
    }

    pub fn with_criteria(mut self, criteria: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.acceptance_criteria = criteria.into_iter().map(Into::into).collect();
        self
    }

    pub fn summary(&self) -> &str {
        &self.summary
    }
}

impl fmt::Display for Goal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.summary)
    }
}

/// Context carried by the agent across transitions.
#[derive(Debug, Clone)]
pub struct AgentContext {
    /// Working directory or project root.
    pub workspace: String,
    /// Environment metadata (OS, tools available, etc.).
    pub environment: std::collections::HashMap<String, String>,
}

impl AgentContext {
    pub fn new(workspace: impl Into<String>) -> Self {
        Self {
            workspace: workspace.into(),
            environment: std::collections::HashMap::new(),
        }
    }
}

/// A record of a state transition for auditability.
#[derive(Debug, Clone)]
pub struct TransitionRecord {
    pub timestamp: DateTime<Utc>,
    pub from: String,
    pub to: String,
    pub detail: String,
}

/// Session core data that persists across state transitions.
///
/// This is what gets moved between state types — the session identity and
/// accumulated context survive, but the capabilities change with state.
#[derive(Debug)]
pub struct SessionCore {
    pub session_id: Uuid,
    pub goal: Option<Goal>,
    pub context: AgentContext,
    pub history: Vec<TransitionRecord>,
}

impl SessionCore {
    pub fn new(context: AgentContext) -> Self {
        Self {
            session_id: Uuid::new_v4(),
            goal: None,
            context,
            history: vec![],
        }
    }

    fn record_transition(&mut self, from: &str, to: &str, detail: String) {
        self.history.push(TransitionRecord {
            timestamp: Utc::now(),
            from: from.into(),
            to: to.into(),
            detail,
        });
    }

    /// Returns the complete transition history for this session.
    pub fn history(&self) -> &[TransitionRecord] {
        &self.history
    }
}

// ---------------------------------------------------------------------------
// Plan types
// ---------------------------------------------------------------------------

/// A draft plan being constructed during the Planning state.
#[derive(Debug)]
pub struct PlanDraft {
    goal: Goal,
    steps: Vec<PlanStep>,
    complete: bool,
}

impl PlanDraft {
    pub fn new(goal: Goal) -> Self {
        Self {
            goal,
            steps: vec![],
            complete: false,
        }
    }

    /// Creates a plan draft from a verification rejection, carrying feedback.
    pub fn from_rejection(_reason: RejectionReason, _results: Vec<ExecutionResult>) -> Self {
        // Phase 1: minimal stub. Real implementation would seed the draft
        // with steps derived from the rejection context.
        Self {
            goal: Goal::new("Re-plan after verification rejection"),
            steps: vec![],
            complete: false,
        }
    }

    /// Creates a plan draft from an error context for recovery.
    pub fn from_error(_error: AgentError) -> Self {
        // Phase 1: minimal stub.
        Self {
            goal: Goal::new("Re-plan after execution error"),
            steps: vec![],
            complete: false,
        }
    }

    pub fn add_step(&mut self, step: PlanStep) {
        self.steps.push(step);
    }

    pub fn mark_complete(&mut self) {
        self.complete = true;
    }

    pub fn is_complete(&self) -> bool {
        self.complete && !self.steps.is_empty()
    }

    pub fn missing_steps(&self) -> Vec<String> {
        if self.complete {
            vec![]
        } else {
            vec!["plan not marked complete".to_string()]
        }
    }

    /// Returns a reference to the goal summary.
    pub fn goal_summary(&self) -> &str {
        &self.goal.summary
    }

    /// Returns a reference to the plan steps.
    pub fn steps(&self) -> &[PlanStep] {
        &self.steps
    }

    /// Commits the draft into an executable plan.
    pub fn commit(self) -> Result<CommittedPlan, PlanError> {
        if !self.is_complete() {
            return Err(PlanError::Incomplete(self.missing_steps()));
        }
        Ok(CommittedPlan {
            goal: self.goal,
            steps: self.steps,
        })
    }
}

/// A single step in a plan.
#[derive(Debug, Clone)]
pub struct PlanStep {
    pub description: String,
    pub action_spec: ActionSpec,
}

impl PlanStep {
    pub fn new(description: impl Into<String>, action_spec: ActionSpec) -> Self {
        Self {
            description: description.into(),
            action_spec,
        }
    }
}

/// Specification for an action to be executed.
#[derive(Debug, Clone)]
pub struct ActionSpec {
    pub name: String,
    pub arguments: serde_json::Value,
}

impl ActionSpec {
    pub fn new(name: impl Into<String>, arguments: serde_json::Value) -> Self {
        Self {
            name: name.into(),
            arguments,
        }
    }
}

/// A committed plan ready for execution.
#[derive(Debug)]
pub struct CommittedPlan {
    pub goal: Goal,
    pub steps: Vec<PlanStep>,
}

impl CommittedPlan {
    pub fn len(&self) -> usize {
        self.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Execution types
// ---------------------------------------------------------------------------

/// A handle to an action currently in flight.
#[derive(Debug)]
pub struct ActionHandle {
    pub id: Uuid,
    pub spec: ActionSpec,
    pub started_at: std::time::Instant,
}

impl ActionHandle {
    pub fn new(spec: ActionSpec) -> Self {
        Self {
            id: Uuid::new_v4(),
            spec,
            started_at: std::time::Instant::now(),
        }
    }
}

/// Result of executing an action.
#[derive(Debug)]
pub struct ExecutionResult {
    pub action_id: Uuid,
    pub success: bool,
    pub output: String,
    pub completed_at: DateTime<Utc>,
}

impl ExecutionResult {
    pub fn success(action_id: Uuid, output: impl Into<String>) -> Self {
        Self {
            action_id,
            success: true,
            output: output.into(),
            completed_at: Utc::now(),
        }
    }

    pub fn failure(action_id: Uuid, output: impl Into<String>) -> Self {
        Self {
            action_id,
            success: false,
            output: output.into(),
            completed_at: Utc::now(),
        }
    }
}

// ---------------------------------------------------------------------------
// Verification types
// ---------------------------------------------------------------------------

/// Criteria used to verify execution results.
#[derive(Debug)]
pub struct VerificationCriteria {
    pub checks: Vec<String>,
}

impl VerificationCriteria {
    /// Derives verification criteria from a committed plan's acceptance criteria.
    pub fn from_plan(plan: &CommittedPlan) -> Self {
        Self {
            checks: plan.goal.acceptance_criteria.clone(),
        }
    }
}

/// The final outcome of a completed session.
#[derive(Debug)]
pub struct FinalOutcome {
    pub status: OutcomeStatus,
    pub summary: String,
    pub evidence: Vec<String>,
}

impl FinalOutcome {
    pub fn success(summary: impl Into<String>) -> Self {
        Self {
            status: OutcomeStatus::Success,
            summary: summary.into(),
            evidence: vec![],
        }
    }

    pub fn failure(summary: impl Into<String>) -> Self {
        Self {
            status: OutcomeStatus::Failure,
            summary: summary.into(),
            evidence: vec![],
        }
    }

    pub fn add_evidence(mut self, evidence: impl Into<String>) -> Self {
        self.evidence.push(evidence.into());
        self
    }
}

/// Status of a final outcome.
#[derive(Debug, Clone, PartialEq)]
pub enum OutcomeStatus {
    Success,
    Failure,
    Partial,
}

impl fmt::Display for OutcomeStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Success => write!(f, "success"),
            Self::Failure => write!(f, "failure"),
            Self::Partial => write!(f, "partial"),
        }
    }
}

/// Reason a verification was rejected.
#[derive(Debug)]
pub struct RejectionReason {
    pub description: String,
    pub failed_checks: Vec<String>,
}

impl fmt::Display for RejectionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.description)
    }
}

// ---------------------------------------------------------------------------
// Error types
// ---------------------------------------------------------------------------

/// Errors that can occur during planning.
#[derive(Debug, Error)]
pub enum PlanError {
    #[error("plan is incomplete: missing steps: {0:?}")]
    Incomplete(Vec<String>),
    #[error("invalid plan structure: {0}")]
    InvalidStructure(String),
}

/// Errors that can occur during agent execution.
#[derive(Debug, Error)]
pub enum AgentError {
    #[error("execution error: {0}")]
    Execution(String),
    #[error("timeout after {0:?}")]
    Timeout(std::time::Duration),
    #[error("resource unavailable: {0}")]
    ResourceUnavailable(String),
    #[error("guard denied action: {0}")]
    GuardDenied(String),
}

/// A recovery option available from an error state.
#[derive(Debug)]
pub struct RecoveryOption {
    pub description: String,
    pub strategy: RecoveryStrategy,
}

impl RecoveryOption {
    /// Derives recovery options from an error and partial results.
    pub fn from_error(_error: &AgentError, _results: &[ExecutionResult]) -> Vec<Self> {
        // Phase 1: minimal stub. Real implementation would analyze the error
        // and results to suggest meaningful recovery paths.
        vec![Self {
            description: "Re-plan from scratch with error context".to_string(),
            strategy: RecoveryStrategy::Replan,
        }]
    }
}

/// Strategy for recovering from an error.
#[derive(Debug, Clone)]
pub enum RecoveryStrategy {
    Replan,
    RetryWithAdjustments,
    Abort,
}

// ---------------------------------------------------------------------------
// Memory export
// ---------------------------------------------------------------------------

/// Export of a completed session for the memory system.
#[derive(Debug)]
pub struct MemoryExport {
    pub session_id: Uuid,
    pub goal: Option<Goal>,
    pub transitions: Vec<TransitionRecord>,
    pub outcome: FinalOutcome,
    pub duration: Option<std::time::Duration>,
}

// ---------------------------------------------------------------------------
// The six lifecycle states
// ---------------------------------------------------------------------------

/// Idle state: no active work, ready to accept goals.
#[derive(Debug)]
pub struct IdleSession {
    pub core: SessionCore,
}

impl IdleSession {
    /// Creates a new idle session with the given context.
    pub fn new(context: AgentContext) -> Self {
        Self {
            core: SessionCore::new(context),
        }
    }

    /// Start planning toward a goal.
    pub fn plan(self, goal: Goal) -> Result<PlanningSession, PlanError> {
        let mut core = self.core;
        core.goal = Some(goal.clone());
        core.record_transition(
            "Idle",
            "Planning",
            format!("planning for: {}", goal.summary()),
        );

        let plan_draft = PlanDraft::new(goal);
        Ok(PlanningSession {
            core,
            plan: plan_draft,
        })
    }
}

/// Planning state: goal defined, plan being constructed.
#[derive(Debug)]
pub struct PlanningSession {
    pub core: SessionCore,
    pub plan: PlanDraft,
}

impl PlanningSession {
    /// Adds a step to the current plan draft.
    pub fn add_step(&mut self, step: PlanStep) {
        self.plan.add_step(step);
    }

    /// Marks the plan as complete and ready for commit.
    pub fn mark_plan_complete(&mut self) {
        self.plan.mark_complete();
    }

    /// Commits the plan and begins execution.
    pub fn commit_plan(self) -> Result<ExecutingSession, PlanError> {
        let PlanningSession { core, plan } = self;

        if !plan.is_complete() {
            return Err(PlanError::Incomplete(plan.missing_steps()));
        }

        let committed = plan.commit()?;
        let mut core = core;
        core.record_transition(
            "Planning",
            "Executing",
            format!("committed {} actions", committed.len()),
        );

        Ok(ExecutingSession {
            core,
            committed_plan: committed,
            active_actions: vec![],
            completed_results: vec![],
        })
    }

    /// Aborts planning and returns to idle.
    pub fn abort(self) -> IdleSession {
        let PlanningSession { mut core, .. } = self;
        core.record_transition("Planning", "Idle", "planning aborted".to_string());
        IdleSession { core }
    }
}

/// Executing state: plan committed, actions in flight.
#[derive(Debug)]
pub struct ExecutingSession {
    pub core: SessionCore,
    pub committed_plan: CommittedPlan,
    pub active_actions: Vec<ActionHandle>,
    pub completed_results: Vec<ExecutionResult>,
}

impl ExecutingSession {
    /// Records the completion of an action.
    pub fn record_result(&mut self, result: ExecutionResult) {
        self.completed_results.push(result);
    }

    /// All actions complete — move to verification.
    pub fn complete_actions(mut self) -> VerifyingSession {
        let results = std::mem::take(&mut self.completed_results);
        let mut core = self.core;
        core.record_transition(
            "Executing",
            "Verifying",
            format!("{} actions completed", results.len()),
        );

        VerifyingSession {
            core,
            results,
            criteria: VerificationCriteria::from_plan(&self.committed_plan),
        }
    }

    /// Execution failed — move to error state with recovery options.
    pub fn fail(mut self, error: AgentError) -> ErrorSession {
        let results = std::mem::take(&mut self.completed_results);
        let mut core = self.core;
        core.record_transition("Executing", "Error", format!("execution failed: {}", error));

        let recovery_options = RecoveryOption::from_error(&error, &results);

        ErrorSession {
            core,
            error,
            recovery_options,
        }
    }
}

/// Verifying state: all actions complete, outcomes being evaluated.
#[derive(Debug)]
pub struct VerifyingSession {
    pub core: SessionCore,
    pub results: Vec<ExecutionResult>,
    pub criteria: VerificationCriteria,
}

impl VerifyingSession {
    /// Verification passed — session complete.
    pub fn accept(self, outcome: FinalOutcome) -> DoneSession {
        let VerifyingSession { mut core, .. } = self;
        core.record_transition(
            "Verifying",
            "Done",
            format!("outcome: {} ({})", outcome.summary, outcome.status),
        );

        DoneSession { core, outcome }
    }

    /// Verification failed — re-plan with feedback.
    pub fn reject(self, reason: RejectionReason) -> PlanningSession {
        let VerifyingSession {
            mut core, results, ..
        } = self;
        core.record_transition("Verifying", "Planning", format!("rejected: {}", reason));

        PlanningSession {
            core,
            plan: PlanDraft::from_rejection(reason, results),
        }
    }
}

/// Done state: verification complete, outcome recorded. Terminal state.
#[derive(Debug)]
pub struct DoneSession {
    pub core: SessionCore,
    pub outcome: FinalOutcome,
}

impl DoneSession {
    /// Exports the complete transition history to the memory system.
    pub fn export_to_memory(self) -> MemoryExport {
        let duration =
            self.core
                .history
                .first()
                .zip(self.core.history.last())
                .map(|(first, last)| {
                    (last.timestamp - first.timestamp)
                        .to_std()
                        .unwrap_or_default()
                });

        MemoryExport {
            session_id: self.core.session_id,
            goal: self.core.goal,
            transitions: self.core.history,
            outcome: self.outcome,
            duration,
        }
    }
}

/// Error state: recovery or abort required.
#[derive(Debug)]
pub struct ErrorSession {
    pub core: SessionCore,
    pub error: AgentError,
    pub recovery_options: Vec<RecoveryOption>,
}

impl ErrorSession {
    /// Recovers by re-planning from error context.
    pub fn recover(self) -> PlanningSession {
        let ErrorSession {
            mut core, error, ..
        } = self;
        core.record_transition("Error", "Planning", format!("recovering from: {}", error));

        PlanningSession {
            core,
            plan: PlanDraft::from_error(error),
        }
    }

    /// Aborts entirely — return to idle.
    pub fn abort(self) -> IdleSession {
        let ErrorSession { mut core, .. } = self;
        core.record_transition("Error", "Idle", "session aborted".to_string());

        IdleSession { core }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn test_context() -> AgentContext {
        AgentContext::new("/tmp/test-workspace")
    }

    fn test_goal() -> Goal {
        Goal::new("Test goal").with_criteria(vec!["criterion 1", "criterion 2"])
    }

    #[test]
    fn idle_to_planning() {
        let idle = IdleSession::new(test_context());
        let planning = idle.plan(test_goal()).unwrap();
        assert_eq!(planning.core.history.len(), 1);
        assert_eq!(planning.core.history[0].from, "Idle");
        assert_eq!(planning.core.history[0].to, "Planning");
    }

    #[test]
    fn planning_to_executing() {
        let idle = IdleSession::new(test_context());
        let mut planning = idle.plan(test_goal()).unwrap();
        planning.add_step(PlanStep::new(
            "Do something",
            ActionSpec::new("test_action", serde_json::json!({})),
        ));
        planning.mark_plan_complete();

        let executing = planning.commit_plan().unwrap();
        assert_eq!(executing.core.history.len(), 2);
        assert_eq!(executing.committed_plan.len(), 1);
    }

    #[test]
    fn planning_abort_returns_idle() {
        let idle = IdleSession::new(test_context());
        let planning = idle.plan(test_goal()).unwrap();
        let idle_again = planning.abort();
        assert_eq!(idle_again.core.history.len(), 2);
        assert_eq!(idle_again.core.history[1].to, "Idle");
    }

    #[test]
    fn executing_to_verifying() {
        let idle = IdleSession::new(test_context());
        let mut planning = idle.plan(test_goal()).unwrap();
        planning.add_step(PlanStep::new(
            "Do something",
            ActionSpec::new("test_action", serde_json::json!({})),
        ));
        planning.mark_plan_complete();

        let mut executing = planning.commit_plan().unwrap();
        let handle = ActionHandle::new(ActionSpec::new("test_action", serde_json::json!({})));
        executing.record_result(ExecutionResult::success(handle.id, "done"));

        let verifying = executing.complete_actions();
        assert_eq!(verifying.results.len(), 1);
        assert_eq!(verifying.core.history.last().unwrap().to, "Verifying");
    }

    #[test]
    fn executing_to_error() {
        let idle = IdleSession::new(test_context());
        let mut planning = idle.plan(test_goal()).unwrap();
        planning.add_step(PlanStep::new(
            "Do something",
            ActionSpec::new("test_action", serde_json::json!({})),
        ));
        planning.mark_plan_complete();

        let executing = planning.commit_plan().unwrap();
        let error_session = executing.fail(AgentError::Execution("boom".to_string()));
        assert_eq!(error_session.core.history.last().unwrap().to, "Error");
        assert!(!error_session.recovery_options.is_empty());
    }

    #[test]
    fn verifying_accept_to_done() {
        let idle = IdleSession::new(test_context());
        let mut planning = idle.plan(test_goal()).unwrap();
        planning.add_step(PlanStep::new(
            "Do something",
            ActionSpec::new("test_action", serde_json::json!({})),
        ));
        planning.mark_plan_complete();

        let mut executing = planning.commit_plan().unwrap();
        let handle = ActionHandle::new(ActionSpec::new("test_action", serde_json::json!({})));
        executing.record_result(ExecutionResult::success(handle.id, "done"));

        let verifying = executing.complete_actions();
        let done = verifying.accept(FinalOutcome::success("all good"));
        assert_eq!(done.outcome.status, OutcomeStatus::Success);
    }

    #[test]
    fn verifying_reject_to_planning() {
        let idle = IdleSession::new(test_context());
        let mut planning = idle.plan(test_goal()).unwrap();
        planning.add_step(PlanStep::new(
            "Do something",
            ActionSpec::new("test_action", serde_json::json!({})),
        ));
        planning.mark_plan_complete();

        let mut executing = planning.commit_plan().unwrap();
        let handle = ActionHandle::new(ActionSpec::new("test_action", serde_json::json!({})));
        executing.record_result(ExecutionResult::failure(handle.id, "wrong output"));

        let verifying = executing.complete_actions();
        let replanning = verifying.reject(RejectionReason {
            description: "output didn't match".to_string(),
            failed_checks: vec!["criterion 1".to_string()],
        });
        assert_eq!(replanning.core.history.last().unwrap().to, "Planning");
    }

    #[test]
    fn error_recover_to_planning() {
        let idle = IdleSession::new(test_context());
        let mut planning = idle.plan(test_goal()).unwrap();
        planning.add_step(PlanStep::new(
            "Do something",
            ActionSpec::new("test_action", serde_json::json!({})),
        ));
        planning.mark_plan_complete();

        let executing = planning.commit_plan().unwrap();
        let error_session = executing.fail(AgentError::Timeout(std::time::Duration::from_secs(30)));
        let recovered = error_session.recover();
        assert_eq!(recovered.core.history.last().unwrap().to, "Planning");
    }

    #[test]
    fn error_abort_to_idle() {
        let idle = IdleSession::new(test_context());
        let mut planning = idle.plan(test_goal()).unwrap();
        planning.add_step(PlanStep::new(
            "Do something",
            ActionSpec::new("test_action", serde_json::json!({})),
        ));
        planning.mark_plan_complete();

        let executing = planning.commit_plan().unwrap();
        let error_session = executing.fail(AgentError::Execution("fatal".to_string()));
        let idle_again = error_session.abort();
        assert_eq!(idle_again.core.history.last().unwrap().to, "Idle");
    }

    #[test]
    fn done_session_exports_memory() {
        let idle = IdleSession::new(test_context());
        let mut planning = idle.plan(test_goal()).unwrap();
        planning.add_step(PlanStep::new(
            "Do something",
            ActionSpec::new("test_action", serde_json::json!({})),
        ));
        planning.mark_plan_complete();

        let mut executing = planning.commit_plan().unwrap();
        let handle = ActionHandle::new(ActionSpec::new("test_action", serde_json::json!({})));
        executing.record_result(ExecutionResult::success(handle.id, "done"));

        let verifying = executing.complete_actions();
        let done = verifying.accept(FinalOutcome::success("completed"));
        let export = done.export_to_memory();

        assert!(export.goal.is_some());
        assert!(!export.transitions.is_empty());
        assert_eq!(export.transitions.len(), 4); // Idle->Planning, Planning->Executing, Executing->Verifying, Verifying->Done
    }

    #[test]
    fn incomplete_plan_fails_commit() {
        let idle = IdleSession::new(test_context());
        let planning = idle.plan(test_goal()).unwrap();
        let result = planning.commit_plan();
        assert!(matches!(result, Err(PlanError::Incomplete(_))));
    }

    #[test]
    fn full_lifecycle_history_is_complete() {
        // Verify the complete transition history is recorded for auditability.
        let idle = IdleSession::new(test_context());
        let mut planning = idle.plan(test_goal()).unwrap();
        planning.add_step(PlanStep::new(
            "step 1",
            ActionSpec::new("a", serde_json::json!({})),
        ));
        planning.mark_plan_complete();

        let mut executing = planning.commit_plan().unwrap();
        let handle = ActionHandle::new(ActionSpec::new("a", serde_json::json!({})));
        executing.record_result(ExecutionResult::success(handle.id, "ok"));

        let verifying = executing.complete_actions();
        let done = verifying.accept(FinalOutcome::success("done"));

        // Should have 4 transitions: Idle->Planning, Planning->Executing, Executing->Verifying, Verifying->Done
        assert_eq!(done.core.history.len(), 4);
        let states: Vec<&str> = done.core.history.iter().map(|r| r.to.as_str()).collect();
        assert_eq!(states, vec!["Planning", "Executing", "Verifying", "Done"]);
    }
}

/// Runtime state wrapper for the typestate lifecycle.
///
/// The compile-time typestate system enforces transitions at the type level,
/// but MCP tool calls happen at runtime over JSON-RPC. This enum allows storing
/// any session state in a shared location (e.g., `Arc<Mutex<Option<SessionState>>>`)
/// so that sequential MCP tool calls can drive the lifecycle forward.
#[derive(Debug)]
pub enum SessionState {
    Idle(IdleSession),
    Planning(PlanningSession),
    Executing(ExecutingSession),
    Verifying(VerifyingSession),
    Done(DoneSession),
}

impl SessionState {
    /// Returns a human-readable name for the current state.
    pub fn state_name(&self) -> &'static str {
        match self {
            Self::Idle(_) => "Idle",
            Self::Planning(_) => "Planning",
            Self::Executing(_) => "Executing",
            Self::Verifying(_) => "Verifying",
            Self::Done(_) => "Done",
        }
    }

    /// Returns the number of completed steps (for progress reporting).
    pub fn completed_steps(&self) -> usize {
        match self {
            Self::Idle(_) | Self::Planning(_) => 0,
            Self::Executing(e) => e.completed_results.len(),
            Self::Verifying(v) => v.results.len(),
            Self::Done(d) => d.core.history.len().saturating_sub(3), // approximate
        }
    }

    /// Returns the total number of steps in the current plan.
    pub fn total_steps(&self) -> usize {
        match self {
            Self::Idle(_) | Self::Done(_) => 0,
            Self::Planning(p) => p.plan.steps.len(),
            Self::Executing(e) => e.committed_plan.steps.len(),
            Self::Verifying(v) => v.results.len(), // all completed at this point
        }
    }

    /// Returns the goal description if available.
    pub fn goal_description(&self) -> Option<&str> {
        match self {
            Self::Idle(s) => s.core.goal.as_ref().map(|g| g.summary.as_str()),
            Self::Planning(p) => Some(&p.plan.goal_summary()),
            Self::Executing(e) => Some(&e.committed_plan.goal.summary),
            Self::Verifying(v) => v.core.goal.as_ref().map(|g| g.summary.as_str()),
            Self::Done(d) => d.core.goal.as_ref().map(|g| g.summary.as_str()),
        }
    }

    /// Returns the current plan steps with their statuses.
    pub fn step_statuses(&self) -> Vec<(String, String)> {
        match self {
            Self::Idle(_) | Self::Done(_) => vec![],
            Self::Planning(p) => p
                .plan
                .steps()
                .iter()
                .map(|s| (s.description.clone(), "pending".to_string()))
                .collect(),
            Self::Executing(e) => e
                .committed_plan
                .steps
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let status = if i < e.completed_results.len() {
                        "completed"
                    } else {
                        "pending"
                    };
                    (s.description.clone(), status.to_string())
                })
                .collect(),
            Self::Verifying(v) => v
                .results
                .iter()
                .map(|r| (format!("action {}", r.action_id), "completed".to_string()))
                .collect(),
        }
    }

    /// Returns the execution history.
    pub fn history(&self) -> &[TransitionRecord] {
        match self {
            Self::Idle(s) => &s.core.history,
            Self::Planning(p) => &p.core.history,
            Self::Executing(e) => &e.core.history,
            Self::Verifying(v) => &v.core.history,
            Self::Done(d) => &d.core.history,
        }
    }

    /// Creates a new idle session with the given context.
    pub fn new_idle(context: AgentContext) -> Self {
        Self::Idle(IdleSession::new(context))
    }

    /// Transitions from Idle to Planning.
    pub fn plan(self, goal: Goal) -> Result<Self, PlanError> {
        match self {
            Self::Idle(idle) => idle.plan(goal).map(Self::Planning),
            _ => Err(PlanError::InvalidStructure(format!(
                "Cannot plan from {} state",
                self.state_name()
            ))),
        }
    }

    /// Adds a step to the current draft plan.
    pub fn add_step(&mut self, step: PlanStep) {
        if let Self::Planning(p) = self {
            p.add_step(step);
        }
    }

    /// Marks the plan as complete and commits it, transitioning to Executing.
    pub fn commit_plan(self) -> Result<Self, PlanError> {
        match self {
            Self::Planning(mut p) => {
                p.mark_plan_complete();
                p.commit_plan().map(Self::Executing)
            }
            _ => Err(PlanError::InvalidStructure(format!(
                "Cannot commit plan from {} state",
                self.state_name()
            ))),
        }
    }

    /// Records an execution result for the current step.
    pub fn record_result(&mut self, result: ExecutionResult) {
        if let Self::Executing(e) = self {
            e.record_result(result);
        }
    }

    /// Completes all actions and transitions to Verifying.
    pub fn complete_actions(self) -> Result<Self, PlanError> {
        match self {
            Self::Executing(e) => Ok(Self::Verifying(e.complete_actions())),
            _ => Err(PlanError::InvalidStructure(format!(
                "Cannot complete actions from {} state",
                self.state_name()
            ))),
        }
    }

    /// Accepts the outcome and transitions to Done.
    pub fn accept(self, outcome: FinalOutcome) -> Result<Self, PlanError> {
        match self {
            Self::Verifying(v) => Ok(Self::Done(v.accept(outcome))),
            _ => Err(PlanError::InvalidStructure(format!(
                "Cannot accept from {} state",
                self.state_name()
            ))),
        }
    }

    /// Rejects the outcome, returning to Planning for rework.
    pub fn reject(self, reason: RejectionReason) -> Result<Self, PlanError> {
        match self {
            Self::Verifying(v) => Ok(Self::Planning(v.reject(reason))),
            _ => Err(PlanError::InvalidStructure(format!(
                "Cannot reject from {} state",
                self.state_name()
            ))),
        }
    }

    /// Aborts the session, returning to Idle.
    pub fn abort(self) -> Self {
        match self {
            Self::Planning(p) => Self::Idle(p.abort()),
            other => other, // Only Planning has abort; others continue or are terminal
        }
    }

    /// Returns true if the session is in a terminal state.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Done(_))
    }
}
