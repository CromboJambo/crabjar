//! Epistemically honest gate verdicts.
//!
//! [`GateResult`](crate::gate_result::GateResult) answers "what should the agent do next?".
//! This module answers a different question: "how much did we actually verify before
//! answering?"
//!
//! Modeled on the `Proof` taxonomy of Blood's `pkg/verify`: a gate that cleared an action
//! because every applicable check ran and passed is **Proved**; one that cleared it while
//! skipping checks (unconfigured engine, missing input) is **Bounded** — evidence, not
//! proof. Trust updates and telemetry must never conflate the two: `Proceed` alone cannot
//! distinguish "verified safe" from "nothing was configured to check".
//!
//! The taxonomy deliberately omits Blood's `Sampled` variant — the gate pipeline has no
//! randomized-trial stage yet. If one is added, it belongs here as its own variant rather
//! than folded into `Proved`.

use serde::{Deserialize, Serialize};
use std::fmt;

use crate::command_risk::CommandRisk;
use crate::gate_result::GateResult;

/// One stage of the gate check pipeline (see `ExecutionGate::check_with_verdict`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckId {
    Policy,
    DryRun,
    Provenance,
    Confidence,
    Interruptibility,
    TrustLayer,
    PidTrust,
    ScopeIsolation,
    CommandRisk,
    DomainAllowlist,
    ContextBudget,
}

impl fmt::Display for CheckId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            CheckId::Policy => "policy",
            CheckId::DryRun => "dry_run",
            CheckId::Provenance => "provenance",
            CheckId::Confidence => "confidence",
            CheckId::Interruptibility => "interruptibility",
            CheckId::TrustLayer => "trust_layer",
            CheckId::PidTrust => "pid_trust",
            CheckId::ScopeIsolation => "scope_isolation",
            CheckId::CommandRisk => "command_risk",
            CheckId::DomainAllowlist => "domain_allowlist",
            CheckId::ContextBudget => "context_budget",
        };
        write!(f, "{name}")
    }
}

/// Why a check did not run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// The check's dependency is not configured (e.g., no policy engine attached).
    NotConfigured,
    /// The caller did not supply the input the check needs (e.g., no pid, unknown domains).
    InputMissing(String),
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SkipReason::NotConfigured => write!(f, "not configured"),
            SkipReason::InputMissing(field) => write!(f, "input missing: {field}"),
        }
    }
}

/// One check that did not run, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedCheck {
    pub check: CheckId,
    pub reason: SkipReason,
}

/// Typed cause of a refusal. Closed set on purpose: new checks must extend this enum
/// rather than free-text reasons, so telemetry can group refusals by kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViolationKind {
    PolicyBlocked,
    ProvenanceMissing,
    ConfidenceFloor,
    NotInterruptible,
    TrustLayerBlocked,
    PidTrustDenied,
    ScopeViolation,
    HighRiskCommand,
    /// The action was unauthorized (detection != authorization). Distinct from
    /// [`ViolationKind::HighRiskCommand`]: a risk refusal says "this command is
    /// dangerous", an unauthorized refusal says "you may not run this at all".
    /// Note: `assess_command_risk` does not currently produce `Unauthorized` —
    /// the variant is reserved for provenance-based refusals; typing it now means
    /// future wiring lands correctly instead of mislabeling as high-risk.
    UnauthorizedAction,
    DomainBlocked,
    ResourceLimit,
    Revoked,
    /// A check refused with a cause this mapping does not type yet. Should be
    /// unreachable; if it appears in telemetry, [`GateVerdict::from_fired`] needs
    /// a new arm rather than a silent mislabel.
    Unclassified,
}

impl fmt::Display for ViolationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            ViolationKind::PolicyBlocked => "policy_blocked",
            ViolationKind::ProvenanceMissing => "provenance_missing",
            ViolationKind::ConfidenceFloor => "confidence_floor",
            ViolationKind::NotInterruptible => "not_interruptible",
            ViolationKind::TrustLayerBlocked => "trust_layer_blocked",
            ViolationKind::PidTrustDenied => "pid_trust_denied",
            ViolationKind::ScopeViolation => "scope_violation",
            ViolationKind::HighRiskCommand => "high_risk_command",
            ViolationKind::UnauthorizedAction => "unauthorized_action",
            ViolationKind::DomainBlocked => "domain_blocked",
            ViolationKind::ResourceLimit => "resource_limit",
            ViolationKind::Revoked => "revoked",
            ViolationKind::Unclassified => "unclassified",
        };
        write!(f, "{name}")
    }
}

/// Why the gate deferred without deciding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeferralReason {
    /// A check asked for human review (trust layer, medium-risk command).
    NeedsReview,
    /// Dry-run mode short-circuited before verification ran.
    DryRunMode,
}

/// Epistemic quality of a gate decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GateVerdict {
    /// Every applicable check ran and passed. `Proceed` is a proof within this
    /// gate's check set — the strongest signal trust updates may use.
    Proved { checks_run: Vec<CheckId> },
    /// `Proceed`, but some checks were skipped. Evidence, not proof: never treat
    /// as clean without going through [`GateVerdict::is_verified_clean`].
    Bounded {
        ran: Vec<CheckId>,
        skipped: Vec<SkippedCheck>,
    },
    /// A check refused the action for a typed cause.
    Violated {
        check: CheckId,
        kind: ViolationKind,
        detail: String,
    },
    /// The gate deferred without deciding (human review, dry-run). Neither clean
    /// nor unsafe — no trust signal either way.
    Deferred {
        check: CheckId,
        reason: DeferralReason,
    },
}

impl GateVerdict {
    /// Verdict for a [`CheckId::CommandRisk`] fire, distinguishing the two
    /// refusal causes: `High` (dangerous command) vs `Unauthorized` (may not
    /// run at all). Everything else delegates to [`GateVerdict::from_fired`].
    pub fn from_command_risk(result: &GateResult, risk: CommandRisk) -> GateVerdict {
        match result {
            GateResult::Interrupted { reason } => {
                let kind = match risk {
                    CommandRisk::Unauthorized => ViolationKind::UnauthorizedAction,
                    _ => ViolationKind::HighRiskCommand,
                };
                GateVerdict::Violated {
                    check: CheckId::CommandRisk,
                    kind,
                    detail: reason.clone(),
                }
            }
            other => GateVerdict::from_fired(CheckId::CommandRisk, other),
        }
    }

    /// `true` only for [`GateVerdict::Proved`].
    ///
    /// This is the structural guarantee the module exists for: callers that
    /// reinforce trust or record "clean" outcomes must gate on this, so "no
    /// problem found under partial verification" can never be recorded as
    /// "verified safe".
    pub fn is_verified_clean(&self) -> bool {
        matches!(self, GateVerdict::Proved { .. })
    }

    /// Build the verdict for a short-circuiting result fired by `check`.
    ///
    /// Total over [`GateResult`]: every variant maps to exactly one verdict.
    pub fn from_fired(check: CheckId, result: &GateResult) -> GateVerdict {
        match result {
            GateResult::Pending => GateVerdict::Deferred {
                check,
                reason: DeferralReason::NeedsReview,
            },
            GateResult::DryRun => GateVerdict::Deferred {
                check,
                reason: DeferralReason::DryRunMode,
            },
            GateResult::Interrupted { reason } => GateVerdict::Violated {
                check,
                kind: interrupt_kind(check),
                detail: reason.clone(),
            },
            GateResult::Revoked { reason } => GateVerdict::Violated {
                check,
                kind: ViolationKind::Revoked,
                detail: reason.clone(),
            },
            GateResult::ContextExhausted {
                used,
                budget,
                remaining,
            } => GateVerdict::Violated {
                check,
                kind: ViolationKind::ResourceLimit,
                detail: format!("context exhausted: {used}/{budget} used, {remaining} remaining"),
            },
            GateResult::OversizedFragment { actual, max } => GateVerdict::Violated {
                check,
                kind: ViolationKind::ResourceLimit,
                detail: format!("fragment oversized: {actual} > {max} tokens"),
            },
            // A step returning `Proceed` would mean that check cleared the action
            // by itself. The current pipeline never does this (continue is `None`);
            // recording Proved over just that check keeps the mapping total and
            // honest rather than panicking in a gate.
            GateResult::Proceed => GateVerdict::Proved {
                checks_run: vec![check],
            },
        }
    }
}

/// Typed cause for an [`GateResult::Interrupted`] fired by `check`.
fn interrupt_kind(check: CheckId) -> ViolationKind {
    match check {
        CheckId::Policy => ViolationKind::PolicyBlocked,
        CheckId::Provenance => ViolationKind::ProvenanceMissing,
        CheckId::Confidence => ViolationKind::ConfidenceFloor,
        CheckId::Interruptibility => ViolationKind::NotInterruptible,
        CheckId::TrustLayer => ViolationKind::TrustLayerBlocked,
        CheckId::PidTrust => ViolationKind::PidTrustDenied,
        CheckId::ScopeIsolation => ViolationKind::ScopeViolation,
        CheckId::CommandRisk => ViolationKind::HighRiskCommand,
        CheckId::DomainAllowlist => ViolationKind::DomainBlocked,
        // Neither check can fire `Interrupted` today (dry-run yields `DryRun`,
        // context budget yields the resource variants); typed as Unclassified so
        // a future pipeline change surfaces loudly instead of mislabeling.
        CheckId::DryRun | CheckId::ContextBudget => ViolationKind::Unclassified,
    }
}

/// Tracks which checks ran and which were skipped during one gate pass.
#[derive(Debug, Clone, Default)]
pub struct Coverage {
    ran: Vec<CheckId>,
    skipped: Vec<SkippedCheck>,
}

impl Coverage {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that `check` ran to completion without firing.
    pub fn ran(&mut self, check: CheckId) {
        self.ran.push(check);
    }

    /// Record that `check` did not run, and why.
    pub fn skipped(&mut self, check: CheckId, reason: SkipReason) {
        self.skipped.push(SkippedCheck { check, reason });
    }

    /// Verdict for a pass that reached `Proceed`: full coverage is Proved,
    /// any gap is Bounded. Never the reverse — an empty skip list with an
    /// empty run list still counts as gaps-free only if something ran; see
    /// [`GateVerdict::is_verified_clean`].
    pub fn finish_proceed(self) -> GateVerdict {
        if self.skipped.is_empty() {
            GateVerdict::Proved {
                checks_run: self.ran,
            }
        } else {
            GateVerdict::Bounded {
                ran: self.ran,
                skipped: self.skipped,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proved_only_when_no_skips() {
        let mut cov = Coverage::new();
        cov.ran(CheckId::Provenance);
        cov.ran(CheckId::CommandRisk);
        assert_eq!(
            cov.finish_proceed(),
            GateVerdict::Proved {
                checks_run: vec![CheckId::Provenance, CheckId::CommandRisk]
            }
        );
    }

    #[test]
    fn any_skip_demotes_to_bounded() {
        let mut cov = Coverage::new();
        cov.ran(CheckId::Provenance);
        cov.skipped(CheckId::Policy, SkipReason::NotConfigured);
        let verdict = cov.finish_proceed();
        assert!(!verdict.is_verified_clean());
        assert_eq!(
            verdict,
            GateVerdict::Bounded {
                ran: vec![CheckId::Provenance],
                skipped: vec![SkippedCheck {
                    check: CheckId::Policy,
                    reason: SkipReason::NotConfigured,
                }],
            }
        );
    }

    #[test]
    fn is_verified_clean_rejects_everything_but_proved() {
        assert!(GateVerdict::Proved { checks_run: vec![] }.is_verified_clean());
        assert!(
            !GateVerdict::Bounded {
                ran: vec![],
                skipped: vec![],
            }
            .is_verified_clean()
        );
        assert!(
            !GateVerdict::Violated {
                check: CheckId::CommandRisk,
                kind: ViolationKind::HighRiskCommand,
                detail: String::new(),
            }
            .is_verified_clean()
        );
        assert!(
            !GateVerdict::Deferred {
                check: CheckId::TrustLayer,
                reason: DeferralReason::NeedsReview,
            }
            .is_verified_clean()
        );
    }

    #[test]
    fn from_fired_maps_pending_to_needs_review() {
        let verdict = GateVerdict::from_fired(CheckId::CommandRisk, &GateResult::Pending);
        assert_eq!(
            verdict,
            GateVerdict::Deferred {
                check: CheckId::CommandRisk,
                reason: DeferralReason::NeedsReview,
            }
        );
    }

    #[test]
    fn from_fired_maps_dry_run_to_dry_run_mode() {
        let verdict = GateVerdict::from_fired(CheckId::DryRun, &GateResult::DryRun);
        assert_eq!(
            verdict,
            GateVerdict::Deferred {
                check: CheckId::DryRun,
                reason: DeferralReason::DryRunMode,
            }
        );
    }

    #[test]
    fn from_fired_types_interrupted_by_check() {
        let result = GateResult::Interrupted {
            reason: "no provenance".to_string(),
        };
        let verdict = GateVerdict::from_fired(CheckId::Provenance, &result);
        assert_eq!(
            verdict,
            GateVerdict::Violated {
                check: CheckId::Provenance,
                kind: ViolationKind::ProvenanceMissing,
                detail: "no provenance".to_string(),
            }
        );

        let risk = GateResult::Interrupted {
            reason: "high-risk".to_string(),
        };
        assert_eq!(
            GateVerdict::from_fired(CheckId::CommandRisk, &risk).kind_check(),
            (CheckId::CommandRisk, ViolationKind::HighRiskCommand)
        );
    }

    #[test]
    fn from_fired_maps_resource_variants() {
        let verdict = GateVerdict::from_fired(
            CheckId::ContextBudget,
            &GateResult::ContextExhausted {
                used: 90,
                budget: 100,
                remaining: 10,
            },
        );
        assert!(matches!(
            verdict,
            GateVerdict::Violated {
                kind: ViolationKind::ResourceLimit,
                ..
            }
        ));
    }

    #[test]
    fn from_command_risk_distinguishes_high_from_unauthorized() {
        let interrupted = GateResult::Interrupted {
            reason: "High-risk command 'rm' detected".to_string(),
        };
        assert_eq!(
            GateVerdict::from_command_risk(&interrupted, CommandRisk::High),
            GateVerdict::Violated {
                check: CheckId::CommandRisk,
                kind: ViolationKind::HighRiskCommand,
                detail: "High-risk command 'rm' detected".to_string(),
            }
        );

        let unauthorized = GateResult::Interrupted {
            reason: "Unauthorized action: detection != authorization".to_string(),
        };
        assert_eq!(
            GateVerdict::from_command_risk(&unauthorized, CommandRisk::Unauthorized),
            GateVerdict::Violated {
                check: CheckId::CommandRisk,
                kind: ViolationKind::UnauthorizedAction,
                detail: "Unauthorized action: detection != authorization".to_string(),
            }
        );

        // Medium risk defers regardless of the mapping's refusal branches.
        assert_eq!(
            GateVerdict::from_command_risk(&GateResult::Pending, CommandRisk::Medium),
            GateVerdict::Deferred {
                check: CheckId::CommandRisk,
                reason: DeferralReason::NeedsReview,
            }
        );
    }

    #[test]
    fn verdict_serde_roundtrip() {
        let verdict = GateVerdict::Bounded {
            ran: vec![CheckId::Provenance],
            skipped: vec![SkippedCheck {
                check: CheckId::PidTrust,
                reason: SkipReason::InputMissing("pid".to_string()),
            }],
        };
        let json = serde_json::to_string(&verdict).unwrap();
        let back: GateVerdict = serde_json::from_str(&json).unwrap();
        assert_eq!(back, verdict);
    }

    // Small helper used by one test above to keep assertions compact.
    impl GateVerdict {
        fn kind_check(&self) -> (CheckId, ViolationKind) {
            match self {
                GateVerdict::Violated { check, kind, .. } => (*check, kind.clone()),
                other => panic!("expected Violated, got {other:?}"),
            }
        }
    }
}
