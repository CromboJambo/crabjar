//! Trybuild negative compile tests for the typestate agent lifecycle.
//!
//! These tests prove that invalid state transitions are unrepresentable at
//! compile time — the core safety guarantee of the typestate pattern.
//! Each test file defines minimal versions of the typestate types following
//! the same structure as `crates/orchestrator/src/typestate.rs`, then attempts
//! an invalid transition that must fail to compile.
//!
//! This is Success Criterion #1 from TYPESTATE-AGENT-LIFECYCLE-SPEC.md:
//! "Invalid state transitions are compile errors, verified by negative tests."

#[test]
fn typestate_negative_compile_tests() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/typestate_negative/*.rs");
}
