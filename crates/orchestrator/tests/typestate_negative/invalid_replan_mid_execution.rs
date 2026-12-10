//! Negative test: cannot re-plan mid-execution.
//! ExecutingSession has no plan method — must fail → Error → recover first.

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
    fn fail(self) -> ErrorSession {
        ErrorSession { core: self.core }
    }
}

struct ErrorSession {
    core: SessionCore,
}

impl ErrorSession {
    fn recover(self) -> PlanningSession {
        PlanningSession { core: self.core }
    }
}

fn main() {
    let idle = IdleSession {
        core: SessionCore { session_id: 1 },
    };
    let planning = idle.plan();
    let executing = planning.commit_plan();
    // ERROR: no method named `plan` found for struct `ExecutingSession`
    executing.plan();
}
