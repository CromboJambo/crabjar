//! Negative test: cannot accept outcome before executing.
//! PlanningSession has no accept method — verification must happen after execution.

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

struct VerifyingSession {
    core: SessionCore,
}

impl VerifyingSession {
    fn accept(self) -> DoneSession {
        DoneSession { core: self.core }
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
    // ERROR: no method named `accept` found for struct `PlanningSession`
    planning.accept();
}
