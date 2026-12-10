# Typestate Agent Lifecycle Spec

**Date**: 2026-12-09
**Status**: Proposed
**Inspiration**: Water Flow Path Dependency conversation — "Rust makes certain invalid transitions difficult or impossible to express in the first place"
**Related Specs**: RUSTC_ARCHITECTURE_LESSONS.md (Technique 3: Typestate Patterns via PhantomData)

## 1. Executive Summary

CrabJar's agent orchestration currently manages session state procedurally — states are represented as strings or enums checked at runtime. This means invalid state transitions (executing an action before planning, approving a denied guard, resuming a completed session) are caught at runtime if they're caught at all.

This spec proposes encoding the agent lifecycle as **typestate**: each state is a distinct type, and transitions are methods that consume one state type and produce another. Invalid transitions become compile errors, not runtime failures. This is the direct application of the principle from the Water Flow conversation: "Rust makes certain invalid transitions difficult or impossible to express in the first place."

### Current State (Procedural)

```rust
// Current pattern: state is a string/enum checked at runtime
pub enum SessionState {
    Idle,
    Planning,
    Executing,
    Verifying,
    Done,
    Error,
}

impl Orchestrator {
    pub fn execute_action(&mut self, action: Action) -> Result<()> {
        // Runtime check — could be forgotten or bypassed
        if self.state != SessionState::Executing {
            return Err(StateError::NotExecuting);
        }
        // ... execute
    }
}
```

### Proposed State (Typestate)

```rust
// Typestate: each state is a distinct type
pub struct IdleSession { /* session data */ }
pub struct PlanningSession { inner: SessionCore, plan: Option<Plan> }
pub struct ExecutingSession { inner: SessionCore, active_actions: Vec<ActionHandle> }
pub struct VerifyingSession { inner: SessionCore, results: Vec<ExecutionResult> }
pub struct DoneSession { inner: SessionCore, outcome: Outcome }

// Transitions are methods that consume self and return the next state
impl IdleSession {
    pub fn plan(self, goal: Goal) -> Result<PlanningSession, PlanError> { ... }
}

impl PlanningSession {
    pub fn commit_plan(self) -> Result<ExecutingSession, PlanError> { ... }
    pub fn abort(self) -> IdleSession { ... }
}

impl ExecutingSession {
    pub fn complete_actions(self) -> VerifyingSession { ... }
    pub fn fail(self, error: ExecutionError) -> ErrorSession { ... }
}

// Invalid transitions don't compile:
// let done = idle.execute_action(action);  // ERROR: no method execute_action on IdleSession
```

## 2. Agent Lifecycle State Machine

### 2.1 States

| State | Type | Invariant | Can hold |
|-------|------|-----------|----------|
| Idle | `IdleSession` | No active work, ready to accept goals | Session config only |
| Planning | `PlanningSession` | Goal defined, plan being constructed | Goal + partial/complete plan |
| Executing | `ExecutingSession` | Plan committed, actions in flight | Active action handles + results so far |
| Verifying | `VerifyingSession` | All actions complete, outcomes being evaluated | Execution results + verification criteria |
| Done | `DoneSession` | Verification complete, outcome recorded | Final outcome + evidence trail |
| Error | `ErrorSession` | Recovery or abort required | Error context + recovery options |

### 2.2 Valid Transitions

```
Idle ──plan(goal)──► Planning
Planning ──commit_plan()──► Executing
Planning ──abort()──► Idle
Executing ──complete_actions()──► Verifying
Executing ──fail(err)──► Error
Verifying ──accept(outcome)──► Done
Verifying ──reject(reason)──► Planning  (re-plan with feedback)
Error ──recover()──► Planning  (re-plan from error context)
Error ──abort()──► Idle
Done ──(terminal)──►
```

### 2.3 Invalid Transitions (Compile Errors)

- `IdleSession::execute_action()` — can't execute without planning
- `PlanningSession::accept(outcome)` — can't accept before executing
- `ExecutingSession::plan(goal)` — can't re-plan mid-execution (must fail → Error → recover first)
- `DoneSession::anything()` — terminal state, no further transitions
- `VerifyingSession::execute_action()` — verification is read-only; must reject → Planning to act again

## 3. Implementation Design

### 3.1 Core Types

```rust
// crates/orchestrator/src/typestate.rs

use std::marker::PhantomData;
use uuid::Uuid;

/// Session core data that persists across state transitions.
/// This is what gets moved between state types — the session identity
/// and accumulated context survive, but the capabilities change with state.
#[derive(Debug)]
pub struct SessionCore {
    pub session_id: Uuid,
    pub goal: Option<Goal>,
    pub context: AgentContext,
    pub history: Vec<TransitionRecord>,
}

impl SessionCore {
    fn record_transition(&mut self, from: &str, to: &str, detail: String) {
        self.history.push(TransitionRecord {
            timestamp: chrono::Utc::now(),
            from: from.into(),
            to: to.into(),
            detail,
        });
    }
}

/// The six lifecycle states. Each wraps SessionCore plus state-specific data.
pub struct IdleSession {
    pub core: SessionCore,
}

pub struct PlanningSession {
    pub core: SessionCore,
    pub plan: PlanDraft,
}

pub struct ExecutingSession {
    pub core: SessionCore,
    pub committed_plan: CommittedPlan,
    pub active_actions: Vec<ActionHandle>,
    pub completed_results: Vec<ExecutionResult>,
}

pub struct VerifyingSession {
    pub core: SessionCore,
    pub results: Vec<ExecutionResult>,
    pub criteria: VerificationCriteria,
}

pub struct DoneSession {
    pub core: SessionCore,
    pub outcome: FinalOutcome,
}

pub struct ErrorSession {
    pub core: SessionCore,
    pub error: AgentError,
    pub recovery_options: Vec<RecoveryOption>,
}
```

### 3.2 Transition Methods

Each transition method consumes `self` (the current state) and returns the next state type. This is the key mechanism: you can't call a transition that doesn't exist for your current state because the method simply isn't defined on that type.

```rust
impl IdleSession {
    /// Start planning toward a goal.
    pub fn plan(self, goal: Goal) -> Result<PlanningSession, PlanError> {
        let mut core = self.core;
        core.goal = Some(goal.clone());
        core.record_transition("Idle", "Planning", format!("planning for: {}", goal.summary()));
        
        let plan_draft = PlanDraft::new(goal);
        Ok(PlanningSession { core, plan: plan_draft })
    }
}

impl PlanningSession {
    /// Commit the plan and begin execution.
    pub fn commit_plan(self) -> Result<ExecutingSession, PlanError> {
        let PlanningSession { core, plan } = self;
        
        if !plan.is_complete() {
            return Err(PlanError::Incomplete(plan.missing_steps()));
        }
        
        let committed = plan.commit()?;
        let mut core = core;
        core.record_transition("Planning", "Executing", format!("committed {} actions", committed.len()));
        
        Ok(ExecutingSession {
            core,
            committed_plan: committed,
            active_actions: vec![],
            completed_results: vec![],
        })
    }
    
    /// Abort planning and return to idle.
    pub fn abort(self) -> IdleSession {
        let PlanningSession { mut core, .. } = self;
        core.record_transition("Planning", "Idle", "planning aborted");
        IdleSession { core }
    }
}

impl ExecutingSession {
    /// All actions complete — move to verification.
    pub fn complete_actions(mut self) -> VerifyingSession {
        let results = std::mem::take(&mut self.completed_results);
        let mut core = self.core;
        core.record_transition("Executing", "Verifying", format!("{} actions completed", results.len()));
        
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
        
        ErrorSession {
            core,
            error,
            recovery_options: RecoveryOption::from_error(&error, &results),
        }
    }
}

impl VerifyingSession {
    /// Verification passed — session complete.
    pub fn accept(self, outcome: FinalOutcome) -> DoneSession {
        let VerifyingSession { mut core, .. } = self;
        core.record_transition("Verifying", "Done", format!("outcome: {}", outcome.summary()));
        
        DoneSession { core, outcome }
    }
    
    /// Verification failed — re-plan with feedback.
    pub fn reject(self, reason: RejectionReason) -> PlanningSession {
        let VerifyingSession { mut core, results, .. } = self;
        core.record_transition("Verifying", "Planning", format!("rejected: {}", reason));
        
        PlanningSession {
            core,
            plan: PlanDraft::from_rejection(reason, results),
        }
    }
}

impl ErrorSession {
    /// Recover by re-planning from error context.
    pub fn recover(self) -> PlanningSession {
        let ErrorSession { mut core, error, .. } = self;
        core.record_transition("Error", "Planning", format!("recovering from: {}", error));
        
        PlanningSession {
            core,
            plan: PlanDraft::from_error(error),
        }
    }
    
    /// Abort entirely — return to idle.
    pub fn abort(self) -> IdleSession {
        let ErrorSession { mut core, .. } = self;
        core.record_transition("Error", "Idle", "session aborted");
        
        IdleSession { core }
    }
}

// DoneSession is terminal — no transition methods defined.
```

### 3.3 Type-Safe Action Execution

The typestate pattern extends to individual actions within the Executing state:

```rust
/// An action handle that tracks its own lifecycle.
pub enum ActionState {
    Pending(PendingAction),
    Running(RunningAction),
    Completed(CompletedAction),
    Failed(FailedAction),
}

impl ActionState {
    /// Start a pending action — only valid if currently Pending.
    pub fn start(self) -> Result<RunningAction, ActionError> {
        match self {
            ActionState::Pending(action) => action.spawn().map(ActionState::Running),
            _ => Err(ActionError::InvalidTransition("start called on non-pending action")),
        }
    }
    
    /// Collect results — only valid if currently Running.
    pub fn collect(self) -> Result<CompletedAction, ActionError> {
        match self {
            ActionState::Running(action) => action.await_completion().map(ActionState::Completed),
            _ => Err(ActionError::InvalidTransition("collect called on non-running action")),
        }
    }
}
```

For full typestate on actions (where each state is a distinct type), see the extension in §5.

## 4. Integration with Existing CrabJar Components

### 4.1 Guard System Integration

The guard system (GateConcierge + JEV Arbiter) fits naturally into the typestate model:

```rust
impl ExecutingSession {
    /// Execute a single action through the guard pipeline.
    /// The guard's ConciergeOutcome determines the next state.
    pub async fn execute_gated(
        mut self,
        action: Action,
        concierge: &GateConcierge,
        arbiter: &JevArbiter,
    ) -> Result<Self, GateError> {
        let outcome = concierge.evaluate(&action, &self.core.context).await?;
        
        match outcome {
            ConciergeOutcome::Approved => {
                let result = self.execute_action(action).await?;
                self.completed_results.push(result);
                Ok(self)
            }
            ConciergeOutcome::Denied { reason } => {
                // Action denied — record but continue with remaining actions
                self.core.record_transition(
                    "Executing", 
                    "Executing", 
                    format!("action denied: {}", reason),
                );
                Ok(self)
            }
            ConciergeOutcome::Queued => {
                // Run JEV arbiter
                let arbiter_outcome = arbiter.evaluate(&action, &self.core.context).await?;
                match arbiter_outcome {
                    ArbiterOutcome::Approved => {
                        let result = self.execute_action(action).await?;
                        self.completed_results.push(result);
                        Ok(self)
                    }
                    ArbiterOutcome::Denied { reason } => {
                        self.core.record_transition(
                            "Executing", 
                            "Executing", 
                            format!("arbiter denied: {}", reason),
                        );
                        Ok(self)
                    }
                    ArbiterOutcome::Escalated => {
                        // Escalate to human — pause execution
                        return Err(GateError::HumanApprovalRequired(action));
                    }
                }
            }
        }
    }
}
```

### 4.2 Memory Integration

The session history (`core.history`) becomes a first-class artifact for the memory system:

```rust
impl DoneSession {
    /// Export the complete transition history to the memory system.
    pub fn export_to_memory(self) -> MemoryExport {
        MemoryExport {
            session_id: self.core.session_id,
            goal: self.core.goal,
            transitions: self.core.history,
            outcome: self.outcome,
            duration: self.core.history.first().zip(self.core.history.last())
                .map(|(first, last)| last.timestamp - first.timestamp),
        }
    }
}
```

### 4.3 Query System Integration

When the query system (Pattern 1 from RUSTC_ARCHITECTURE_LESSONS.md) is implemented, each state transition becomes a query:

```rust
// Each transition is a memoizable query
query plan_session(session: SessionKey, goal: Goal) -> PlanningSession {
    depends_on(load_session_context)
}

query commit_plan(session: SessionKey) -> ExecutingSession {
    depends_on(plan_session)
    validates(plan_is_complete)
}
```

The typestate types become the query result types, making the dependency graph type-safe as well.

## 5. Extension: Full Typestate for Actions

For maximum safety, individual actions can also use distinct types per state (rather than an enum):

```rust
pub struct PendingAction {
    pub spec: ActionSpec,
    pub dependencies: Vec<ActionId>,
}

pub struct RunningAction {
    pub handle: ProcessHandle,
    pub started_at: Instant,
    pub timeout: Duration,
}

pub struct CompletedAction {
    pub result: ExecutionResult,
    pub completed_at: Instant,
    pub duration: Duration,
}

pub struct FailedAction {
    pub error: ExecutionError,
    pub partial_output: Option<PartialOutput>,
    pub failed_at: Instant,
}

impl PendingAction {
    pub fn spawn(self) -> Result<RunningAction, SpawnError> { ... }
}

impl RunningAction {
    pub async fn await_completion(self) -> Result<CompletedAction, ExecutionError> { ... }
}

// You can't call await_completion on a PendingAction — it doesn't have that method.
```

**Trade-off**: This is more type-safe but more verbose. Start with the enum approach (§3.3) and migrate to full typestate if runtime transition errors are observed in practice.

## 6. Migration Path

### Phase 1: Parallel Types (Weeks 1-2)
- Define the six state types alongside existing procedural code
- Implement transition methods that delegate to existing logic
- No behavior change — typestate is a wrapper around current implementation

### Phase 2: Orchestrator Refactor (Weeks 3-4)
- Refactor `run_session()` to use typestate transitions
- Each step of the procedural loop becomes a transition method call
- Existing tests should pass unchanged (behavior preserved)

### Phase 3: Guard Integration (Weeks 5-6)
- Integrate GateConcierge and JEV Arbiter into ExecutingSession transitions
- Type-safe escalation paths for human approval
- Error recovery through ErrorSession state

### Phase 4: Action Typestate (Weeks 7-8, optional)
- Migrate from ActionState enum to full typestate for actions
- Only if Phase 1-3 reveal transition safety gaps worth closing

### Phase 5: Query System Integration (Weeks 9-12)
- Once the query system crate exists, make transitions into queries
- Type-safe dependency graph with memoization

## 7. Success Criteria

1. **Compile-time safety**: Invalid state transitions are compile errors, verified by negative tests (`#[should_not_compile]` or trybuild)
2. **Behavioral equivalence**: All existing orchestrator tests pass after migration (no behavior change in Phase 1-2)
3. **Transition auditability**: Every session has a complete transition history in `core.history`
4. **Guard integration**: GateConcierge outcomes map cleanly to typestate transitions with no runtime state checks
5. **Developer experience**: New developers can understand valid state transitions by reading the type definitions alone (no need to trace runtime logic)

## 8. Negative Tests (Proving Invalid Transitions Are Impossible)

Use `trybuild` or compile-fail tests to verify that invalid transitions don't compile:

```rust
// tests/typestate_negative/invalid_transition_execute_before_plan.rs
use crabjar_orchestrator::typestate::*;

fn main() {
    let idle = IdleSession::new();
    // This should NOT compile — no execute_action method on IdleSession
    let _ = idle.execute_action(Action::new("test"));
}
```

```rust
// tests/typestate_negative/invalid_transition_accept_before_execute.rs
use crabjar_orchestrator::typestate::*;

fn main() {
    let planning = PlanningSession::new();
    // This should NOT compile — no accept method on PlanningSession
    let _ = planning.accept(FinalOutcome::Success);
}
```

These tests are the causal correctness equivalent for the typestate system: they prove that the invalid states are not just unlikely, but unrepresentable.

## 9. Relationship to Intelligence/Recovery Hypothesis

The Water Flow conversation defined intelligence as "the speed at which a system can recover from discovering that its current trajectory is suboptimal." The typestate model directly supports this:

- **Discovery**: Verification fails (`VerifyingSession::reject`) or execution errors (`ExecutingSession::fail`)
- **Recovery**: Type-safe transition to `PlanningSession` with error/rejection context
- **Speed**: No runtime state validation overhead; recovery path is a single method call with all context preserved in `SessionCore`

The typestate system makes the recovery path explicit and type-checked. You can't accidentally drop context during recovery because `SessionCore` moves with the state — the goal, history, and accumulated results are always available when re-planning.

## 10. References

- Water Flow Path Dependency conversation (ChatGPT, 2026-12-09): "Rust makes certain invalid transitions difficult or impossible to express in the first place"
- RUSTC_ARCHITECTURE_LESSONS.md: Technique 3 (Typestate Patterns via PhantomData), Appendix A.4
- rustc typestate examples: `Single<T>` / `WithoutArgs<T>` in rustc_attr_parsing
- Existing CrabJar components: GateConcierge, JEV Arbiter (RUSTC_ARCHITECTURE_LESSONS.md Step 1-2)
