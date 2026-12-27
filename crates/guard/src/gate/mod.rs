//! ExecutionGate — the single authorization boundary for all tool execution.
//!
//! This is the single point where the system transitions from detection to action.
//! Detection != authorization: knowing *** happened does not grant the right to change what happens.

use std::path::PathBuf;
use tracing::{debug, info, warn};

pub use crate::command_risk::{CommandRisk, HIGH_RISK_COMMANDS, MEDIUM_RISK_COMMANDS};
pub use crate::context_budget::ContextBudget;
pub use crate::domain_allowlist::{DomainAllowlist, DomainCheckError};
use crate::gate_context::GateContext;
use crate::gate_result::GateResult;
use crate::guard_db::{GuardDb, GuardDbError};
pub use crate::policy_types::{PolicyContext, PolicyEngine, PolicyResult};
use crate::risk_config::RiskConfig;
use crate::trust::TrustManager;
use crate::verdict::{CheckId, Coverage, GateVerdict, SkipReason};

mod command_risk;
mod pid_trust;
mod policy;
mod provenance;

/// Execution gate that combines trust-layer gating with command security checks.
pub struct ExecutionGate<'a> {
    trust: TrustManager<'a>,
    dry_run: bool,
    risk_config: RiskConfig,
    domain_allowlist: DomainAllowlist,
    /// Optional policy engine for declarative policy evaluation.
    /// When set, runs as a pre-check before the existing gate logic.
    /// If no policy engine is configured, falls back to static gate behavior (backward compatible).
    policy_engine: Option<Box<dyn PolicyEngine>>,
}

impl<'a> ExecutionGate<'a> {
    pub fn new(db: &'a GuardDb, dry_run: bool, _root: impl Into<PathBuf>) -> Self {
        let _ = _root;
        Self {
            trust: TrustManager::new(db),
            dry_run,
            risk_config: RiskConfig::default(),
            domain_allowlist: DomainAllowlist::new(),
            policy_engine: None,
        }
    }

    /// Set the policy engine for this gate.
    pub fn with_policy_engine(mut self, engine: Box<dyn PolicyEngine>) -> Self {
        self.policy_engine = Some(engine);
        self
    }

    pub fn with_risk_config(mut self, risk_config: RiskConfig) -> Self {
        self.risk_config = risk_config;
        self
    }

    /// Run the full gate check before executing an action.
    ///
    /// The gate enforces a pipeline of checks. Each check returns `Some(result)`
    /// to short-circuit with that result, or `None` to continue to the next check.
    /// If all checks pass, execution proceeds.
    pub fn check(&self, ctx: GateContext<'_>) -> Result<GateResult, GuardDbError> {
        self.check_with_verdict(ctx)
            .map(|(result, _verdict)| result)
    }

    /// Like [`check`](Self::check), but also returns the epistemic
    /// [`GateVerdict`] recording which checks ran and which were skipped.
    ///
    /// Telemetry and trust updates should use this entry point: a bare
    /// `Proceed` cannot distinguish "every applicable check ran and passed"
    /// (`Proved`) from "proceeded with verification gaps" (`Bounded`). See
    /// the `verdict` module for the taxonomy.
    pub fn check_with_verdict(
        &self,
        ctx: GateContext<'_>,
    ) -> Result<(GateResult, GateVerdict), GuardDbError> {
        let mut cov = Coverage::new();

        // 1. Policy engine pre-check (if configured)
        if self.policy_engine.is_none() {
            cov.skipped(CheckId::Policy, SkipReason::NotConfigured);
        } else if let Some(result) = self.check_policy(&ctx)? {
            return Ok((
                result.clone(),
                GateVerdict::from_fired(CheckId::Policy, &result),
            ));
        } else {
            cov.ran(CheckId::Policy);
        }

        // 2. Dry-run check (always runs; short-circuits in dry-run mode)
        if let Some(result) = self.check_dry_run(&ctx) {
            return Ok((
                result.clone(),
                GateVerdict::from_fired(CheckId::DryRun, &result),
            ));
        }
        cov.ran(CheckId::DryRun);

        // 3. Provenance verification: source_event_id must exist in action_requests
        if let Some(result) = self.check_provenance(&ctx)? {
            return Ok((
                result.clone(),
                GateVerdict::from_fired(CheckId::Provenance, &result),
            ));
        }
        cov.ran(CheckId::Provenance);

        // 4. Confidence threshold
        if let Some(result) = self.check_confidence(&ctx) {
            return Ok((
                result.clone(),
                GateVerdict::from_fired(CheckId::Confidence, &result),
            ));
        }
        cov.ran(CheckId::Confidence);

        // 5. Interruptibility check
        if let Some(result) = self.check_interruptibility(&ctx) {
            return Ok((
                result.clone(),
                GateVerdict::from_fired(CheckId::Interruptibility, &result),
            ));
        }
        cov.ran(CheckId::Interruptibility);

        // 6. Trust layer check
        if let Some(result) = self.check_trust_layer(&ctx)? {
            return Ok((
                result.clone(),
                GateVerdict::from_fired(CheckId::TrustLayer, &result),
            ));
        }
        cov.ran(CheckId::TrustLayer);

        // 7. PID trust check (Option B: per-process trust layers)
        if ctx.pid.is_none() {
            cov.skipped(
                CheckId::PidTrust,
                SkipReason::InputMissing("pid".to_string()),
            );
        } else if let Some(result) = self.check_pid_trust(&ctx)? {
            return Ok((
                result.clone(),
                GateVerdict::from_fired(CheckId::PidTrust, &result),
            ));
        } else {
            cov.ran(CheckId::PidTrust);
        }

        // 8. Scope isolation check
        if ctx.scope.is_none() || ctx.target_scope.is_none() {
            cov.skipped(
                CheckId::ScopeIsolation,
                SkipReason::InputMissing("scope/target_scope".to_string()),
            );
        } else if let Some(result) = self.check_scope_isolation(&ctx) {
            return Ok((
                result.clone(),
                GateVerdict::from_fired(CheckId::ScopeIsolation, &result),
            ));
        } else {
            cov.ran(CheckId::ScopeIsolation);
        }

        // 9. Command risk assessment (always runs)
        if let Some((result, risk)) = self.check_command_risk(&ctx) {
            return Ok((
                result.clone(),
                GateVerdict::from_command_risk(&result, risk),
            ));
        }
        cov.ran(CheckId::CommandRisk);

        // 10. Domain allowlist check (if domains are known)
        if ctx.domains.is_empty() {
            cov.skipped(
                CheckId::DomainAllowlist,
                SkipReason::InputMissing("domains".to_string()),
            );
        } else if let Some(result) = self.check_domain_allowlist(&ctx)? {
            return Ok((
                result.clone(),
                GateVerdict::from_fired(CheckId::DomainAllowlist, &result),
            ));
        } else {
            cov.ran(CheckId::DomainAllowlist);
        }

        // 11. Context budget check (only when both budget and fragment size are known)
        if ctx.context_budget.is_none() || ctx.context_fragment_tokens.is_none() {
            cov.skipped(
                CheckId::ContextBudget,
                SkipReason::InputMissing("context_budget/fragment_tokens".to_string()),
            );
        } else if let Some(result) = self.check_context_budget(&ctx) {
            return Ok((
                result.clone(),
                GateVerdict::from_fired(CheckId::ContextBudget, &result),
            ));
        } else {
            cov.ran(CheckId::ContextBudget);
        }

        Ok((GateResult::Proceed, cov.finish_proceed()))
    }

    /// Policy engine pre-check (if configured).
    fn check_policy(&self, ctx: &GateContext<'_>) -> Result<Option<GateResult>, GuardDbError> {
        if let Some(gate_result) = policy::run_policy_check(self.policy_engine.as_deref(), ctx) {
            debug!(
                action = %ctx.action_type,
                policy_source = self.policy_engine.as_ref().map(|e| e.source_description()),
                "Policy engine pre-check returned: {:?}",
                gate_result
            );
            return Ok(Some(gate_result));
        }
        Ok(None)
    }

    /// Dry-run check.
    fn check_dry_run(&self, ctx: &GateContext<'_>) -> Option<GateResult> {
        if self.dry_run {
            info!(
                action = %ctx.action_type,
                trust_layer = ctx.trust_layer,
                "Dry-run: would execute action"
            );
            return Some(GateResult::DryRun);
        }
        None
    }

    /// Provenance verification: source_event_id must exist in action_requests.
    fn check_provenance(&self, ctx: &GateContext<'_>) -> Result<Option<GateResult>, GuardDbError> {
        let provenance_exists = if let Some(id) = ctx.source_event_id {
            provenance::verify_provenance(&self.trust.conn(), id)?
        } else {
            false
        };

        if !provenance_exists {
            let reason = "No provenance found in GuardDb; detection != authorization".to_string();
            warn!(action = %ctx.action_type, %reason, "Gate interrupted");
            return Ok(Some(GateResult::Interrupted { reason }));
        }
        Ok(None)
    }

    /// Confidence threshold check.
    fn check_confidence(&self, ctx: &GateContext<'_>) -> Option<GateResult> {
        if ctx.confidence.get() < self.risk_config.confidence_floor {
            let reason = format!(
                "Confidence {:.3} below floor {:.3}; must surface before execution",
                ctx.confidence.get(),
                self.risk_config.confidence_floor
            );
            warn!(
                action = %ctx.action_type,
                confidence = ctx.confidence.get(),
                %reason,
                "Gate interrupted"
            );
            return Some(GateResult::Interrupted { reason });
        }
        None
    }

    /// Interruptibility check.
    fn check_interruptibility(&self, ctx: &GateContext<'_>) -> Option<GateResult> {
        if !ctx.can_interrupt {
            let reason =
                "Action cannot be interrupted; gate safety requirement not met".to_string();
            warn!(action = %ctx.action_type, %reason, "Gate interrupted");
            return Some(GateResult::Interrupted { reason });
        }
        None
    }

    /// Trust layer check.
    fn check_trust_layer(&self, ctx: &GateContext<'_>) -> Result<Option<GateResult>, GuardDbError> {
        let can_auto = self.trust.can_auto_execute(ctx.trust_layer)?;
        let needs_review = self.trust.requires_review(ctx.trust_layer)?;

        if needs_review {
            debug!(
                action = %ctx.action_type,
                trust_layer = ctx.trust_layer,
                "Action requires human review"
            );
            return Ok(Some(GateResult::Pending));
        }

        if !can_auto {
            let reason = format!(
                "Trust layer {} does not allow auto-execute",
                ctx.trust_layer
            );
            return Ok(Some(GateResult::Interrupted { reason }));
        }
        Ok(None)
    }

    /// PID trust check (Option B: per-process trust layers).
    fn check_pid_trust(&self, ctx: &GateContext<'_>) -> Result<Option<GateResult>, GuardDbError> {
        if let Some(pid) = ctx.pid
            && let Some(gate_result) =
                pid_trust::check_pid_trust(&self.trust.conn(), pid, ctx.command, &self.risk_config)?
        {
            return Ok(Some(gate_result));
        }
        Ok(None)
    }

    /// Scope isolation check.
    fn check_scope_isolation(&self, ctx: &GateContext<'_>) -> Option<GateResult> {
        if let (Some(actor_scope), Some(target_scope)) = (&ctx.scope, &ctx.target_scope)
            && !actor_scope.can_access(target_scope)
        {
            // Check for valid CrossScopeAuth bypass
            let cross_scope_allowed = ctx.cross_scope_auth.as_ref().is_some_and(|auth| {
                auth.is_valid(3600)
                    && auth.actor_scope == *actor_scope
                    && auth.target_scope == *target_scope
            });

            if !cross_scope_allowed {
                let reason = format!(
                    "Scope isolation: {} cannot access {}",
                    actor_scope.to_scope_string(),
                    target_scope.to_scope_string()
                );
                warn!(
                    action = %ctx.action_type,
                    actor = %actor_scope,
                    target = %target_scope,
                    %reason,
                    "Scope isolation blocked"
                );
                return Some(GateResult::Interrupted { reason });
            }

            debug!(
                action = %ctx.action_type,
                actor = %actor_scope,
                target = %target_scope,
                reason = ctx.cross_scope_auth.as_ref().map(|a| a.reason.as_str()).unwrap_or(""),
                "Cross-scope operation authorized via CrossScopeAuth"
            );
        }
        None
    }

    /// Command risk assessment. Returns the fired result alongside the assessed
    /// risk level so the verdict mapping can distinguish `High` from
    /// `Unauthorized` without re-assessing (single evaluation, no drift).
    fn check_command_risk(&self, ctx: &GateContext<'_>) -> Option<(GateResult, CommandRisk)> {
        let risk = command_risk::assess_command_risk(ctx.command, &ctx.args, &self.risk_config);
        match risk {
            CommandRisk::High => Some((
                GateResult::Interrupted {
                    reason: format!("High-risk command '{}' detected", ctx.command),
                },
                risk,
            )),
            CommandRisk::Medium => {
                debug!(
                    action = %ctx.action_type,
                    command = %ctx.command,
                    "Medium-risk command requires review"
                );
                Some((GateResult::Pending, risk))
            }
            CommandRisk::Low => {
                debug!(action = %ctx.action_type, "Low-risk command approved");
                None
            }
            CommandRisk::Unauthorized => Some((
                GateResult::Interrupted {
                    reason: "Unauthorized action: detection != authorization".to_string(),
                },
                risk,
            )),
        }
    }

    /// Domain allowlist check (if domains are known).
    fn check_domain_allowlist(
        &self,
        ctx: &GateContext<'_>,
    ) -> Result<Option<GateResult>, GuardDbError> {
        if !ctx.domains.is_empty() {
            for domain in &ctx.domains {
                match self
                    .domain_allowlist
                    .check_for_trust_layer(domain, ctx.trust_layer)
                {
                    Ok(trust_level) => {
                        debug!(
                            action = %ctx.action_type,
                            domain = %domain,
                            trust_level = %trust_level,
                            "Domain allowlist: checked"
                        );
                    }
                    Err(e) => {
                        let reason = format!(
                            "Domain allowlist: {} for domain '{}' at trust layer {}",
                            e, domain, ctx.trust_layer
                        );
                        warn!(
                            action = %ctx.action_type,
                            domain = %domain,
                            %reason,
                            "Domain allowlist blocked"
                        );
                        return Ok(Some(GateResult::Interrupted { reason }));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Context budget check (Q12: wire in but leave pretty open).
    fn check_context_budget(&self, ctx: &GateContext<'_>) -> Option<GateResult> {
        if let (Some(budget), fragment_tokens) = (&ctx.context_budget, ctx.context_fragment_tokens)
        {
            // Per-fragment hard cap (Codex spec: 10K tokens)
            if let Some(tokens) = fragment_tokens
                && tokens > crate::context_budget::MAX_TOKENS_PER_FRAGMENT
            {
                return Some(GateResult::OversizedFragment {
                    actual: tokens,
                    max: crate::context_budget::MAX_TOKENS_PER_FRAGMENT,
                });
            }

            // Warn at 80% utilization (loose bounds per Q12)
            if let Some(remaining) = budget.warn_if_approaching() {
                warn!(
                    action = %ctx.action_type,
                    used = budget.used(),
                    remaining = remaining,
                    budget = budget.budget(),
                    "Context budget approaching limit"
                );
            }

            // Reserve tokens for this action's context
            if let Some(tokens) = fragment_tokens
                && !budget.can_fit(tokens)
            {
                return Some(GateResult::ContextExhausted {
                    used: budget.used(),
                    budget: budget.budget(),
                    remaining: budget.remaining(),
                });
            }
        }
        None
    }

    /// Gate knowledge write based on source.
    ///
    /// External-sourced writes always land in quarantine (pending) regardless
    /// of confidence. User/Agent writes follow normal trust layer gating.
    pub fn check_knowledge_write(&self, source: &str) -> Result<GateResult, GuardDbError> {
        match source {
            "external" => {
                debug!(
                    source = source,
                    "Knowledge write from external source → quarantine"
                );
                Ok(GateResult::Pending)
            }
            "agent" | "system" => {
                debug!(source = source, "Knowledge write from trusted source");
                Ok(GateResult::Proceed)
            }
            "user" => {
                debug!(source = source, "User writes are trusted");
                Ok(GateResult::Proceed)
            }
            _ => {
                warn!(
                    source = source,
                    "Unknown knowledge write source → quarantine"
                );
                Ok(GateResult::Pending)
            }
        }
    }
}
