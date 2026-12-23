//! Selection strategies — how the picker decides what to activate.
//!
//! [`SelectionStrategy`] is the seam: MVP ships [`TriggerMatcher`] (deterministic,
//! no LLM). A future JEV escalation backend plugs in behind the same trait without
//! changing [`crate::picker::Picker`].

use crate::capability::{Capability, Selection, TaskContext, tokenize};
use crate::error::Result;
use std::collections::HashSet;

/// A strategy that proposes which capabilities to activate for a task.
pub trait SelectionStrategy: Send + Sync {
    /// Propose activations given a task context and the full catalog.
    ///
    /// Implementations must not mutate state; committing is the picker's job.
    fn select(&self, ctx: &TaskContext, capabilities: &[Capability]) -> Result<Selection>;
}

/// Default strategy: deterministic token-overlap matching on name/description/triggers/tags.
///
/// Scores each capability by the fraction of task tokens it covers (word-level set
/// intersection — no substring false positives). Mirrors Hermes-style description-driven
/// skill matching; requires no LLM. Capabilities scoring at or above `threshold` are
/// proposed for activation, highest score first.
#[derive(Debug, Clone)]
pub struct TriggerMatcher {
    /// Minimum overlap score (0.0-1.0) required to activate a capability.
    pub threshold: f64,
}

impl Default for TriggerMatcher {
    fn default() -> Self {
        Self { threshold: 0.34 }
    }
}

impl TriggerMatcher {
    /// Create a matcher with an explicit threshold.
    #[must_use]
    pub fn new(threshold: f64) -> Self {
        Self { threshold }
    }

    /// Fraction of `ctx_tokens` covered by the capability's token set.
    fn score(&self, ctx_tokens: &HashSet<String>, cap: &Capability) -> f64 {
        if ctx_tokens.is_empty() {
            return 0.0;
        }
        let cap_tokens: HashSet<String> = cap.tokens().into_iter().collect();
        let hits = ctx_tokens.intersection(&cap_tokens).count();
        hits as f64 / ctx_tokens.len() as f64
    }
}

impl SelectionStrategy for TriggerMatcher {
    fn select(&self, ctx: &TaskContext, capabilities: &[Capability]) -> Result<Selection> {
        let mut ctx_tokens: HashSet<String> = tokenize(&ctx.description).into_iter().collect();
        for t in &ctx.tags {
            ctx_tokens.extend(tokenize(t));
        }

        let mut scored: Vec<(f64, String)> = capabilities
            .iter()
            .map(|c| (self.score(&ctx_tokens, c), c.id.clone()))
            .filter(|(s, _)| *s >= self.threshold && *s > 0.0)
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

        let activate: Vec<String> = scored.iter().map(|(_, id)| id.clone()).collect();
        let confidence = scored.first().map_or(0.0, |(s, _)| *s);
        let rationale = if activate.is_empty() {
            format!(
                "no capability matched above threshold {:.2}",
                self.threshold
            )
        } else {
            format!(
                "{} capabilities matched (top: {}, score {:.2})",
                activate.len(),
                activate[0],
                confidence
            )
        };

        Ok(Selection {
            activate,
            deactivate: Vec::new(),
            rationale,
            confidence,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::CapabilityKind;

    fn cap(id: &str, name: &str, desc: &str) -> Capability {
        Capability {
            id: id.to_string(),
            name: name.to_string(),
            kind: CapabilityKind::Skill,
            description: desc.to_string(),
            triggers: Vec::new(),
            tags: Vec::new(),
            origin: "skills-dir".to_string(),
            execution_policy: "low_risk".to_string(),
            trust_layer: 3,
        }
    }

    #[test]
    fn matcher_selects_relevant_capability() {
        let caps = vec![
            cap(
                "skill:cargo-graph",
                "cargo-graph",
                "Dependency graph analysis for Cargo.toml crates",
            ),
            cap("skill:cooking", "cooking", "Recipes and kitchen techniques"),
        ];
        let ctx = TaskContext {
            description: "reason about the dependency graph in Cargo.toml".to_string(),
            tags: vec![],
            session_id: "s1".to_string(),
        };
        let sel = TriggerMatcher::default().select(&ctx, &caps).unwrap();
        assert!(sel.activate.contains(&"skill:cargo-graph".to_string()));
        assert!(!sel.activate.contains(&"skill:cooking".to_string()));
        assert!(sel.confidence > 0.0);
    }

    #[test]
    fn matcher_returns_empty_when_nothing_matches() {
        let caps = vec![cap(
            "skill:cooking",
            "cooking",
            "Recipes and kitchen techniques",
        )];
        let ctx = TaskContext {
            description: "quantum entanglement bell states".to_string(),
            tags: vec![],
            session_id: "s1".to_string(),
        };
        let sel = TriggerMatcher::default().select(&ctx, &caps).unwrap();
        assert!(sel.activate.is_empty());
        assert_eq!(sel.confidence, 0.0);
    }

    #[test]
    fn matcher_respects_threshold() {
        let caps = vec![cap("skill:x", "x", "rust cargo toml dependency")];
        // A task with many tokens where only one overlaps scores low.
        let ctx = TaskContext {
            description: "alpha beta gamma delta epsilon zeta eta theta iota".to_string(),
            tags: vec![],
            session_id: "s1".to_string(),
        };
        let strict = TriggerMatcher::new(0.9).select(&ctx, &caps).unwrap();
        assert!(strict.activate.is_empty());
    }

    #[test]
    fn matcher_uses_tags_as_signal() {
        let mut c = cap("skill:rust", "rust-helper", "Assists with rust projects");
        c.tags.push("cargo".to_string());
        let ctx = TaskContext {
            description: String::new(), // isolate the tag pathway (no dilution)
            tags: vec!["cargo".to_string()],
            session_id: "s1".to_string(),
        };
        let sel = TriggerMatcher::default().select(&ctx, &[c]).unwrap();
        assert!(sel.activate.contains(&"skill:rust".to_string()));
    }
}
