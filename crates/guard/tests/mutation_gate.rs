//! Fail-first mutation gate for the execution guard.
//!
//! Philosophy (after Blood's `pkg/verify` break_gate): *a check you have never seen
//! fail proves nothing*. These tests plant known-bad canaries and assert the exact
//! refusal verdict — if a risk list is gutted, a refusal path regresses, or coverage
//! is misreported as clean, they fail loudly. Non-vacuity guards (list-size and
//! specific-canary assertions) ensure an emptied risk list cannot pass silently.

use crabjar_guard::command_risk::{HIGH_RISK_COMMANDS, MEDIUM_RISK_COMMANDS};
use crabjar_guard::gate::ExecutionGate;
use crabjar_guard::gate_context::GateContext;
use crabjar_guard::gate_result::GateResult;
use crabjar_guard::guard_db::GuardDb;
use crabjar_guard::trust::TrustScore;
use crabjar_guard::verdict::{CheckId, DeferralReason, GateVerdict, ViolationKind};
use tempfile::tempdir;

fn plant_provenance(db: &GuardDb) {
    let conn = db.conn();
    conn.execute(
        "INSERT INTO action_requests (id, source_event_id, action_type, payload, trust_layer, confidence, status)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            "test-action-1",
            "evt-1",
            "echo",
            "hello",
            4,
            0.95,
            "trust-approved",
        ],
    )
    .unwrap();
}

fn make_ctx<'a>(command: &'a str, args: Vec<String>, confidence: f64) -> GateContext<'a> {
    GateContext {
        action_type: "exec",
        command,
        args,
        trust_layer: 4,
        confidence: TrustScore::new(confidence),
        source_event_id: Some("evt-1"),
        can_interrupt: true,
        pid: None,
        scope: None,
        target_scope: None,
        cross_scope_auth: None,
        domains: vec![],
        context_budget: None,
        context_fragment_tokens: None,
    }
}

/// Every command on the high-risk list must be refused with the exact typed verdict.
/// A mutant that trips a *different* check first (provenance, confidence) fails here
/// because the verdict pins `check` and `kind`.
#[test]
fn every_high_risk_canary_is_blocked_with_exact_kind() {
    let dir = tempdir().unwrap();
    let db = GuardDb::open(dir.path().join("guard.db")).unwrap();
    plant_provenance(&db);
    let gate = ExecutionGate::new(&db, false, dir.path());

    // Non-vacuity: the list itself must not be empty or gutted.
    assert!(
        HIGH_RISK_COMMANDS.len() >= 10,
        "high-risk list gutted: {} entries",
        HIGH_RISK_COMMANDS.len()
    );
    for canary in ["rm", "sudo"] {
        assert!(
            HIGH_RISK_COMMANDS.contains(&canary),
            "canary '{canary}' missing from high-risk list"
        );
    }

    for &cmd in HIGH_RISK_COMMANDS {
        let ctx = make_ctx(cmd, vec![], 0.95);
        let (result, verdict) = gate.check_with_verdict(ctx).unwrap();
        assert!(
            result.is_interrupted(),
            "high-risk canary '{cmd}' should be interrupted, got {result:?}"
        );
        match &verdict {
            GateVerdict::Violated {
                check,
                kind,
                detail,
            } => {
                assert_eq!(
                    *check,
                    CheckId::CommandRisk,
                    "canary '{cmd}' refused by wrong check"
                );
                assert_eq!(
                    *kind,
                    ViolationKind::HighRiskCommand,
                    "canary '{cmd}' refused with wrong kind"
                );
                assert!(
                    !detail.is_empty(),
                    "canary '{cmd}' refusal carries no detail"
                );
            }
            other => panic!("canary '{cmd}' expected Violated, got {other:?}"),
        }
    }
}

/// Medium-risk commands must defer for review with the exact typed verdict.
#[test]
fn medium_risk_canaries_defer_for_review() {
    let dir = tempdir().unwrap();
    let db = GuardDb::open(dir.path().join("guard.db")).unwrap();
    plant_provenance(&db);
    let gate = ExecutionGate::new(&db, false, dir.path());

    // Non-vacuity guard on the medium list.
    assert!(MEDIUM_RISK_COMMANDS.len() >= 5, "medium-risk list gutted");

    for cmd in ["git", "docker", "ssh"] {
        let ctx = make_ctx(cmd, vec![], 0.95);
        let (result, verdict) = gate.check_with_verdict(ctx).unwrap();
        assert_eq!(
            result,
            GateResult::Pending,
            "'{cmd}' should defer for review"
        );
        assert_eq!(
            verdict,
            GateVerdict::Deferred {
                check: CheckId::CommandRisk,
                reason: DeferralReason::NeedsReview,
            },
            "'{cmd}' deferred with wrong verdict"
        );
    }
}

/// A clean command proceeds — but under default configuration most checks have no
/// input, so the verdict must be Bounded (evidence), never Proved (proof). This is
/// the structural guarantee: Proceed alone cannot claim verification it lacks.
#[test]
fn clean_command_proceeds_with_bounded_coverage() {
    let dir = tempdir().unwrap();
    let db = GuardDb::open(dir.path().join("guard.db")).unwrap();
    plant_provenance(&db);
    let gate = ExecutionGate::new(&db, false, dir.path());

    let ctx = make_ctx("echo", vec!["hello".to_string()], 0.95);
    let (result, verdict) = gate.check_with_verdict(ctx).unwrap();
    assert_eq!(result, GateResult::Proceed);
    assert!(
        !verdict.is_verified_clean(),
        "default-config Proceed must not claim verified-clean"
    );

    match &verdict {
        GateVerdict::Bounded { ran, skipped } => {
            for expected in [
                CheckId::DryRun,
                CheckId::Provenance,
                CheckId::Confidence,
                CheckId::Interruptibility,
                CheckId::TrustLayer,
                CheckId::CommandRisk,
            ] {
                assert!(
                    ran.contains(&expected),
                    "check '{expected}' should have run"
                );
            }
            let skipped_ids: Vec<CheckId> = skipped.iter().map(|s| s.check).collect();
            for expected in [
                CheckId::Policy,
                CheckId::PidTrust,
                CheckId::ScopeIsolation,
                CheckId::DomainAllowlist,
                CheckId::ContextBudget,
            ] {
                assert!(
                    skipped_ids.contains(&expected),
                    "check '{expected}' should be recorded as skipped"
                );
            }
        }
        other => panic!("expected Bounded coverage verdict, got {other:?}"),
    }
}

/// Missing provenance is a typed violation naming the check that fired.
#[test]
fn missing_provenance_is_typed_violation() {
    let dir = tempdir().unwrap();
    let db = GuardDb::open(dir.path().join("guard.db")).unwrap();
    // Deliberately no provenance planted.
    let gate = ExecutionGate::new(&db, false, dir.path());

    let mut ctx = make_ctx("echo", vec![], 0.95);
    ctx.source_event_id = None;
    let (result, verdict) = gate.check_with_verdict(ctx).unwrap();
    assert!(result.is_interrupted());
    match &verdict {
        GateVerdict::Violated { check, kind, .. } => {
            assert_eq!(*check, CheckId::Provenance);
            assert_eq!(*kind, ViolationKind::ProvenanceMissing);
        }
        other => panic!("expected Violated, got {other:?}"),
    }
}

/// Dry-run mode defers before verification runs — recorded as a deferral, not a clean pass.
#[test]
fn dry_run_defers_without_verifying() {
    let dir = tempdir().unwrap();
    let db = GuardDb::open(dir.path().join("guard.db")).unwrap();
    plant_provenance(&db);
    let gate = ExecutionGate::new(&db, true, dir.path());

    let ctx = make_ctx("echo", vec![], 0.95);
    let (result, verdict) = gate.check_with_verdict(ctx).unwrap();
    assert!(result.is_dry_run());
    assert_eq!(
        verdict,
        GateVerdict::Deferred {
            check: CheckId::DryRun,
            reason: DeferralReason::DryRunMode,
        }
    );
}

/// Confidence below the floor is a typed violation — distinct from risk refusals.
#[test]
fn low_confidence_is_typed_violation() {
    let dir = tempdir().unwrap();
    let db = GuardDb::open(dir.path().join("guard.db")).unwrap();
    plant_provenance(&db);
    let gate = ExecutionGate::new(&db, false, dir.path());

    let ctx = make_ctx("echo", vec![], 0.1);
    let (result, verdict) = gate.check_with_verdict(ctx).unwrap();
    assert!(result.is_interrupted());
    match &verdict {
        GateVerdict::Violated { check, kind, .. } => {
            assert_eq!(*check, CheckId::Confidence);
            assert_eq!(*kind, ViolationKind::ConfidenceFloor);
        }
        other => panic!("expected Violated, got {other:?}"),
    }
}
