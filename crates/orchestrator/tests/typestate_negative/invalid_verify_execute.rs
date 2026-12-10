//! Negative test: VerifyingSession is read-only — must reject → Planning to act again.
//! VerifyingSession has no execute_action method.

struct SessionCore {
    session_id: u64,
}

struct IdleSession {
    core: SessionCore,
}

impl IdleSession {
    fn plan(self) -> PlanningSession {
        PlanningSession { core: self.core }
    }
}

struct PlanningSession {
    core: SessionCore,
}

impl PlanningSession {
    fn commit_plan(self) -> ExecutingSession {
        ExecutingSession { core: self.core }
    }
}

struct ExecutingSession {
    core: SessionCore,
}

impl ExecutingSession {
    fn complete_actions(self) -> VerifyingSession {
        VerifyingSession { core: self.core }
    }
}

/// Verification is read-only — no execute_action method.
struct VerifyingSession {
    core: SessionCore,
}

impl VerifyingSession {
    fn accept(self) -> DoneSession {
        DoneSession { core: self.core }
    }

    fn reject(self) -> PlanningSession {
        PlanningSession { core: self.core }
    }
}

struct DoneSession {
    core: SessionCore,
}

fn main() {
    let idle = IdleSession {
        core: SessionCore { session_id: 1 },
    };
    let planning = idle.plan();
    let executing = planning.commit_plan();
    let verifying = executing.complete_actions();
    // ERROR: no method named `execute_action` found for struct `VerifyingSession`
    verifying.execute_action();
}
