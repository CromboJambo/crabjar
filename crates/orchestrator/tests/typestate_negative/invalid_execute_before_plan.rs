//! Negative test: cannot execute before planning.
//! IdleSession has no execute_action method — execution requires planning first.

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
    fn execute_action(&mut self) {}
}

fn main() {
    let idle = IdleSession {
        core: SessionCore { session_id: 1 },
    };
    // ERROR: no method named `execute_action` found for struct `IdleSession`
    idle.execute_action();
}
