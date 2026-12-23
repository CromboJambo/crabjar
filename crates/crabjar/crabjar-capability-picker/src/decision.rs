//! Decision-model escalation — the optional "brain" behind [`TriggerMatcher`].
//!
//! [`DecisionClient`] is the transport-agnostic port (HTTP, in-process rules,
//! or test mocks — picker never names a concrete). [`JevBackend`] adapts any
//! client to [`SelectionStrategy`]; [`CompositeStrategy`] runs the
//! deterministic matcher first and escalates only when it is unsure, falling
//! back to the matcher result if escalation fails.

use crate::capability::{Capability, CapabilityKind, Selection, TaskContext};
use crate::error::Result;
use crate::rules::InProcessRules;
use crate::strategy::{SelectionStrategy, TriggerMatcher};
use std::sync::Arc;

/// One candidate capability presented to the decision model.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CandidateInfo {
    pub id: String,
    pub name: String,
    /// `"skill"` or `"tool"`.
    pub kind: String,
    pub description: String,
}

/// What the decision model is asked to choose from.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DecisionRequest {
    pub task: String,
    pub tags: Vec<String>,
    pub candidates: Vec<CandidateInfo>,
}

/// The model's answer: capability ids it chose, plus optional metadata.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct DecisionResponse {
    /// Capability ids the model selected (validated against the catalog).
    pub selected: Vec<String>,
    /// Self-reported confidence 0.0-1.0; neutral prior when absent.
    #[serde(default)]
    pub confidence: Option<f64>,
    /// Human-readable justification, when the model provides one.
    #[serde(default)]
    pub rationale: Option<String>,
}

/// Neutral confidence used when a decision client does not self-report.
const NEUTRAL_CONFIDENCE: f64 = 0.5;

/// Transport-agnostic decision port — the glass seam for escalation brains.
///
/// Implementations may be HTTP clients (e.g. `/v1/systemone` or chat
/// completions), in-process rule engines, or test mocks. The picker crate
/// never depends on a concrete transport.
pub trait DecisionClient: Send + Sync {
    /// Ask the brain which candidates fit the task.
    fn decide(&self, request: &DecisionRequest) -> Result<DecisionResponse>;
}

/// [`SelectionStrategy`] backed by a [`DecisionClient`] — the JEV seam.
///
/// Selected ids are validated against the catalog (models can hallucinate);
/// unknown ids are dropped rather than propagated.
pub struct JevBackend {
    client: Arc<dyn DecisionClient>,
    max_candidates: usize,
}

impl JevBackend {
    /// Wrap a decision client as a selection strategy.
    #[must_use]
    pub fn new(client: Arc<dyn DecisionClient>) -> Self {
        Self {
            client,
            max_candidates: 60,
        }
    }

    /// Cap how many candidates are presented per call (bounds prompt size).
    #[must_use]
    pub fn with_max_candidates(mut self, n: usize) -> Self {
        self.max_candidates = n;
        self
    }
}

impl SelectionStrategy for JevBackend {
    fn select(&self, ctx: &TaskContext, capabilities: &[Capability]) -> Result<Selection> {
        let presented = capabilities.len().min(self.max_candidates);
        let candidates: Vec<CandidateInfo> = capabilities
            .iter()
            .take(self.max_candidates)
            .map(|c| CandidateInfo {
                id: c.id.clone(),
                name: c.name.clone(),
                kind: if matches!(c.kind, CapabilityKind::Skill) {
                    "skill"
                } else {
                    "tool"
                }
                .to_string(),
                description: c.description.clone(),
            })
            .collect();

        let request = DecisionRequest {
            task: ctx.description.clone(),
            tags: ctx.tags.clone(),
            candidates,
        };
        let response = self.client.decide(&request)?;

        // The model can hallucinate ids — keep only real catalog entries.
        let selected: Vec<String> = response
            .selected
            .into_iter()
            .filter(|id| capabilities.iter().any(|c| &c.id == id))
            .collect();

        let rationale = response.rationale.unwrap_or_else(|| {
            format!(
                "decision model selected {} of {} candidates",
                selected.len(),
                presented
            )
        });

        Ok(Selection {
            activate: selected,
            deactivate: Vec::new(),
            rationale,
            confidence: response.confidence.unwrap_or(NEUTRAL_CONFIDENCE),
        })
    }
}

/// Matcher-first strategy with optional escalation to a decision model.
///
/// Runs [`TriggerMatcher`] (deterministic, free). When its top confidence is
/// below `escalation_threshold` — or nothing matched — the escalation strategy
/// gets the task instead and its result wins outright. If escalation fails,
/// the matcher result stands and the failure is recorded in the rationale:
/// a dead brain never breaks selection.
pub struct CompositeStrategy {
    matcher: TriggerMatcher,
    escalation: Option<Arc<dyn SelectionStrategy>>,
    escalation_threshold: f64,
}

impl CompositeStrategy {
    /// Matcher-only composite (no escalation).
    #[must_use]
    pub fn new(matcher: TriggerMatcher) -> Self {
        Self {
            matcher,
            escalation: None,
            escalation_threshold: 0.5,
        }
    }

    /// Attach an escalation strategy; it fires when matcher confidence is
    /// below `threshold` or the matcher selected nothing.
    #[must_use]
    pub fn with_escalation(
        mut self,
        escalation: Arc<dyn SelectionStrategy>,
        threshold: f64,
    ) -> Self {
        self.escalation = Some(escalation);
        self.escalation_threshold = threshold;
        self
    }

    /// Whether the matcher result is too weak to trust alone.
    fn needs_escalation(&self, sel: &Selection) -> bool {
        sel.activate.is_empty() || sel.confidence < self.escalation_threshold
    }
}

impl SelectionStrategy for CompositeStrategy {
    fn select(&self, ctx: &TaskContext, capabilities: &[Capability]) -> Result<Selection> {
        let base = self.matcher.select(ctx, capabilities)?;
        let Some(escalation) = &self.escalation else {
            return Ok(base);
        };
        if !self.needs_escalation(&base) {
            return Ok(base);
        }
        match escalation.select(ctx, capabilities) {
            Ok(sel) => Ok(Selection {
                activate: sel.activate,
                deactivate: sel.deactivate,
                rationale: format!(
                    "escalated (matcher confidence {:.2}): {}",
                    base.confidence, sel.rationale
                ),
                confidence: sel.confidence,
            }),
            Err(e) => Ok(Selection {
                activate: base.activate,
                deactivate: base.deactivate,
                rationale: format!(
                    "{}; escalation failed ({}), matcher result kept",
                    base.rationale, e
                ),
                confidence: base.confidence,
            }),
        }
    }
}

/// Default escalation threshold: the rules brain fires when matcher confidence
/// falls below this (or the matcher selected nothing). Mirrors `CompositeStrategy::new`.
pub const DEFAULT_ESCALATION_THRESHOLD: f64 = 0.5;

/// Build the standard selection strategy: [`TriggerMatcher`], optionally escalating
/// weak matches through the in-process rules brain ([`JevBackend`] over
/// [`InProcessRules`]). Single owner of the escalation wiring so CLI and MCP
/// construct identical behavior (spec §10.3 decision (b)). Curated `rules` are
/// supplied by the caller from its config file — policy as data, not library
/// opinion (spec §10.2 philosophy).
#[must_use]
pub fn default_strategy(
    matcher_threshold: f64,
    escalate: bool,
    rules: &[crate::rules::DomainRule],
) -> Box<dyn SelectionStrategy> {
    let matcher = TriggerMatcher::new(matcher_threshold);
    if escalate {
        Box::new(CompositeStrategy::new(matcher).with_escalation(
            Arc::new(JevBackend::new(Arc::new(InProcessRules::new(
                rules.to_vec(),
            )))),
            DEFAULT_ESCALATION_THRESHOLD,
        ))
    } else {
        Box::new(matcher)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::CapabilityKind;
    use crate::error::PickerError;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn cap(id: &str, desc: &str) -> Capability {
        Capability {
            id: id.to_string(),
            name: id.rsplit(':').next().unwrap_or(id).to_string(),
            kind: CapabilityKind::Skill,
            description: desc.to_string(),
            triggers: Vec::new(),
            tags: Vec::new(),
            origin: "test".to_string(),
            execution_policy: "low_risk".to_string(),
            trust_layer: 3,
        }
    }

    fn caps() -> Vec<Capability> {
        vec![
            cap(
                "skill:cargo-graph",
                "Dependency graph analysis for Cargo.toml",
            ),
            cap("skill:cooking", "Recipes and kitchen techniques"),
        ]
    }

    fn ctx(task: &str) -> TaskContext {
        TaskContext {
            description: task.to_string(),
            tags: vec![],
            session_id: "s1".to_string(),
        }
    }

    /// Mock brain: fixed selection, call counter, optional failure.
    struct MockClient {
        selected: Vec<String>,
        calls: AtomicUsize,
        fail: bool,
    }

    impl DecisionClient for MockClient {
        fn decide(&self, _request: &DecisionRequest) -> Result<DecisionResponse> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(PickerError::Decision("mock brain unreachable".into()));
            }
            Ok(DecisionResponse {
                selected: self.selected.clone(),
                confidence: Some(0.9),
                rationale: Some("mock decision".into()),
            })
        }
    }

    fn mock(selected: Vec<&str>, fail: bool) -> Arc<MockClient> {
        Arc::new(MockClient {
            selected: selected.into_iter().map(String::from).collect(),
            calls: AtomicUsize::new(0),
            fail,
        })
    }

    fn backend_of(client: Arc<MockClient>) -> Arc<dyn SelectionStrategy> {
        Arc::new(JevBackend::new(client))
    }

    #[test]
    fn jev_backend_maps_response_and_filters_hallucinations() {
        let client = mock(vec!["skill:cargo-graph", "skill:ghost"], false);
        let sel = JevBackend::new(client)
            .select(&ctx("anything"), &caps())
            .unwrap();
        // The hallucinated id is dropped; the real one survives.
        assert_eq!(sel.activate, vec!["skill:cargo-graph".to_string()]);
        assert_eq!(sel.confidence, 0.9);
        assert_eq!(sel.rationale, "mock decision");
    }

    #[test]
    fn composite_uses_matcher_when_confident() {
        let client = mock(vec![], false);
        let comp = CompositeStrategy::new(TriggerMatcher::default())
            .with_escalation(backend_of(client.clone()), 0.5);
        // Strong token overlap → matcher confident → brain never called.
        let sel = comp
            .select(&ctx("cargo dependency graph analysis"), &caps())
            .unwrap();
        assert!(sel.activate.contains(&"skill:cargo-graph".to_string()));
        assert_eq!(client.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn composite_escalates_when_matcher_unsure() {
        let client = mock(vec!["skill:cooking"], false);
        let comp = CompositeStrategy::new(TriggerMatcher::default())
            .with_escalation(backend_of(client.clone()), 0.5);
        // No overlap → matcher empty → escalate; the brain's choice wins.
        let sel = comp
            .select(&ctx("zzz unrelated task tokens"), &caps())
            .unwrap();
        assert_eq!(client.calls.load(Ordering::SeqCst), 1);
        assert_eq!(sel.activate, vec!["skill:cooking".to_string()]);
        assert!(sel.rationale.starts_with("escalated"));
    }

    #[test]
    fn composite_falls_back_when_escalation_fails() {
        let comp = CompositeStrategy::new(TriggerMatcher::default())
            .with_escalation(backend_of(mock(vec![], true)), 0.5);
        let sel = comp.select(&ctx("zzz unrelated"), &caps()).unwrap();
        // Matcher result stands; failure is visible in the rationale.
        assert!(sel.activate.is_empty());
        assert!(sel.rationale.contains("escalation failed"));
        assert!(sel.rationale.contains("matcher result kept"));
    }

    #[test]
    fn decision_request_serializes_for_transport() {
        let req = DecisionRequest {
            task: "t".into(),
            tags: vec!["x".into()],
            candidates: vec![CandidateInfo {
                id: "skill:a".into(),
                name: "a".into(),
                kind: "skill".into(),
                description: "d".into(),
            }],
        };
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["task"], "t");
        assert_eq!(v["candidates"][0]["id"], "skill:a");
        assert_eq!(v["candidates"][0]["kind"], "skill");
    }
}
