//! Negative test: DoneSession is terminal — no further transitions.
//! DoneSession has no transition methods, only export_to_memory.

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

/// Terminal state — no transition methods defined.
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
    let done = verifying.accept();
    // ERROR: no method named `plan` found for struct `DoneSession`
    done.plan();
}
