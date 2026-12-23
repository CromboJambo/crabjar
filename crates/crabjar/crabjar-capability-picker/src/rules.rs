//! In-process rules brain — spec §10.3 option (b): deterministic, local, no network.
//!
//! [`InProcessRules`] implements [`DecisionClient`] with word-level overlap
//! scoring plus optional [`DomainRule`] boosts. Its job in the escalation
//! path: when [`TriggerMatcher`](crate::strategy::TriggerMatcher) is unsure
//! (nothing crosses the activation threshold), the brain still surfaces the
//! best-effort top-k candidates instead of silence. Rule content is policy —
//! defaults are empty; curate via `with_rules`/`DomainRule`.

use crate::capability::tokenize;
use crate::decision::{DecisionClient, DecisionRequest, DecisionResponse};
use crate::error::{PickerError, Result};
use std::cmp::Ordering;
use std::collections::HashSet;

/// A domain rule: when any `keywords` token appears in the task, candidates
/// whose tokens intersect `match_tokens` get `boost` added to their score.
#[derive(Debug, Clone)]
pub struct DomainRule {
    /// Human-readable rule name (surfaces in the rationale).
    pub name: String,
    /// Task-side trigger tokens (word-level match, lowercase).
    pub keywords: Vec<String>,
    /// Capability-side tokens that receive the boost when a keyword fires.
    pub match_tokens: Vec<String>,
    /// Score added per firing rule (stacks; clamped at 1.0 on output).
    pub boost: f64,
}

impl DomainRule {
    /// Convenience constructor.
    #[must_use]
    pub fn new(name: &str, keywords: &[&str], match_tokens: &[&str], boost: f64) -> Self {
        Self {
            name: name.to_string(),
            keywords: keywords.iter().map(|s| s.to_string()).collect(),
            match_tokens: match_tokens.iter().map(|s| s.to_string()).collect(),
            boost,
        }
    }
}

/// Deterministic in-process decision client (the §10.3(b) brain).
///
/// Scores every candidate by token overlap with the task (+ tags), adds rule
/// boosts, and returns the top `top_k` scores strictly above `floor`. With no
/// rules configured it degrades to best-effort overlap ranking — which is
/// still the point of escalation: weak matches surface instead of vanishing.
#[derive(Debug, Clone)]
pub struct InProcessRules {
    rules: Vec<DomainRule>,
    top_k: usize,
    floor: f64,
}

impl Default for InProcessRules {
    fn default() -> Self {
        Self {
            rules: Vec::new(),
            top_k: 5,
            floor: 0.0,
        }
    }
}

impl InProcessRules {
    /// Build with an explicit rule set (empty = pure overlap ranking).
    #[must_use]
    pub fn new(rules: Vec<DomainRule>) -> Self {
        Self {
            rules,
            ..Self::default()
        }
    }

    /// Cap how many candidates come back (default 5).
    #[must_use]
    pub fn with_top_k(mut self, k: usize) -> Self {
        self.top_k = k;
        self
    }

    /// Minimum score to include a candidate (default 0.0 — any overlap).
    #[must_use]
    pub fn with_floor(mut self, floor: f64) -> Self {
        self.floor = floor;
        self
    }

    /// The configured rules.
    #[must_use]
    pub fn rules(&self) -> &[DomainRule] {
        &self.rules
    }
}

impl DecisionClient for InProcessRules {
    fn decide(&self, request: &DecisionRequest) -> Result<DecisionResponse> {
        let mut task_tokens: HashSet<String> = tokenize(&request.task).into_iter().collect();
        for t in &request.tags {
            task_tokens.extend(tokenize(t));
        }

        // (score, id, fired rule names) per candidate.
        let mut scored: Vec<(f64, String, Vec<String>)> = request
            .candidates
            .iter()
            .map(|c| {
                let cap_tokens: HashSet<String> =
                    tokenize(&format!("{} {}", c.name, c.description))
                        .into_iter()
                        .collect();
                let hits = task_tokens.intersection(&cap_tokens).count();
                let mut score = if task_tokens.is_empty() {
                    0.0
                } else {
                    hits as f64 / task_tokens.len() as f64
                };
                let mut fired: Vec<String> = Vec::new();
                for rule in &self.rules {
                    let keyword_hit = rule.keywords.iter().any(|k| task_tokens.contains(k));
                    if !keyword_hit {
                        continue;
                    }
                    let match_hit = rule.match_tokens.iter().any(|m| cap_tokens.contains(m));
                    if match_hit {
                        score += rule.boost;
                        fired.push(rule.name.clone());
                    }
                }
                (score, c.id.clone(), fired)
            })
            .filter(|(s, _, _)| *s > self.floor && *s > 0.0)
            .collect();

        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
        scored.truncate(self.top_k);

        let selected: Vec<String> = scored.iter().map(|(_, id, _)| id.clone()).collect();
        let confidence = scored.first().map_or(0.0, |(s, _, _)| (*s).min(1.0));

        let mut fired_rules: Vec<&str> = Vec::new();
        for (_, _, names) in &scored {
            for n in names {
                if !fired_rules.contains(&n.as_str()) {
                    fired_rules.push(n);
                }
            }
        }

        let rationale = if selected.is_empty() {
            format!(
                "rules brain: no candidate scored above floor {:.2}",
                self.floor
            )
        } else {
            let rules_note = if fired_rules.is_empty() {
                String::new()
            } else {
                format!("; rules fired: {}", fired_rules.join(", "))
            };
            format!(
                "rules brain: top {} of {} candidates (best {:.2}){}",
                selected.len(),
                request.candidates.len(),
                confidence,
                rules_note
            )
        };

        Ok(DecisionResponse {
            selected,
            confidence: Some(confidence),
            rationale: Some(rationale),
        })
    }
}

// --- Rule-set config file (policy as data; spec §10.2 philosophy) ---

/// Config format: one rule per line, pipe-delimited fields —
/// `name | keyword1,keyword2 | match_token1,match_token2 | boost`.
/// `#` comments and blank lines are ignored. Tokens are lowercased on parse to
/// match [`tokenize`]'s case folding. Errors carry 1-based line numbers so
/// curation mistakes are actionable.
pub fn parse_rules(text: &str) -> Result<Vec<DomainRule>> {
    let mut rules = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let at = |msg: String| PickerError::Config(format!("line {}: {msg}", idx + 1));
        let parts: Vec<&str> = line.split('|').map(str::trim).collect();
        if parts.len() != 4 {
            return Err(at(format!(
                "expected 4 pipe-delimited fields, got {}",
                parts.len()
            )));
        }
        if parts[0].is_empty() {
            return Err(at("rule name is empty".to_string()));
        }
        let tokens = |field: &str| -> Vec<String> {
            field
                .split(',')
                .map(|t| t.trim().to_lowercase())
                .filter(|t| !t.is_empty())
                .collect()
        };
        let keywords = tokens(parts[1]);
        if keywords.is_empty() {
            return Err(at("keyword list is empty".to_string()));
        }
        let match_tokens = tokens(parts[2]);
        if match_tokens.is_empty() {
            return Err(at("match-token list is empty".to_string()));
        }
        let boost: f64 = parts[3]
            .parse()
            .map_err(|_| at(format!("boost {:?} is not a number", parts[3])))?;
        if !(boost > 0.0 && boost <= 1.0) {
            return Err(at(format!("boost {boost} outside (0.0, 1.0]")));
        }
        rules.push(DomainRule {
            name: parts[0].to_string(),
            keywords,
            match_tokens,
            boost,
        });
    }
    Ok(rules)
}

/// Load a rule set from `path`. A missing file yields an empty rule set
/// (graceful — same pattern as the optional tool registry DB); malformed
/// content errors with line numbers.
pub fn load_rules(path: &std::path::Path) -> Result<Vec<DomainRule>> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_rules(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::{CandidateInfo, JevBackend};
    use crate::strategy::{SelectionStrategy, TriggerMatcher};
    use crate::{Capability, CapabilityKind, TaskContext};
    use std::sync::Arc;

    fn cand(id: &str, desc: &str) -> CandidateInfo {
        CandidateInfo {
            id: id.to_string(),
            name: id.rsplit(':').next().unwrap_or(id).to_string(),
            kind: "skill".to_string(),
            description: desc.to_string(),
        }
    }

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

    fn ctx(task: &str) -> TaskContext {
        TaskContext {
            description: task.to_string(),
            tags: vec![],
            session_id: "s1".to_string(),
        }
    }

    #[test]
    fn brain_surfaces_what_the_matcher_threshold_hides() {
        // Weak overlap: below TriggerMatcher's 0.34 activation threshold,
        // but the escalation brain should still propose it.
        let candidates = vec![cand(
            "skill:db-tools",
            "SQL schema migration and database tooling helpers",
        )];
        let task = "refactor database migration scripts for staging environment pipeline rollout";

        let matcher_sel = TriggerMatcher::default()
            .select(
                &ctx(task),
                &[cap("skill:db-tools", candidates[0].description.as_str())],
            )
            .unwrap();
        assert!(
            matcher_sel.activate.is_empty(),
            "matcher should hide this weak match"
        );

        let resp = InProcessRules::default()
            .decide(&DecisionRequest {
                task: task.to_string(),
                tags: vec![],
                candidates,
            })
            .unwrap();
        assert_eq!(resp.selected, vec!["skill:db-tools".to_string()]);
    }

    #[test]
    fn domain_rule_boosts_ranking_and_fires_in_rationale() {
        let rules = vec![DomainRule::new(
            "rust-domain",
            &["cargo", "workspace"],
            &["dependency", "graph"],
            0.5,
        )];
        let candidates = vec![
            cand(
                "skill:cooking",
                "Recipes and kitchen workflows for everyday meals",
            ),
            cand(
                "skill:cargo-graph",
                "Cargo workspace dependency graph analysis",
            ),
        ];
        let resp = InProcessRules::new(rules)
            .decide(&DecisionRequest {
                task: "cargo workspace analysis".to_string(),
                tags: vec![],
                candidates,
            })
            .unwrap();
        // The rule-boosted candidate ranks first despite similar raw overlap.
        assert_eq!(
            resp.selected.first().map(String::as_str),
            Some("skill:cargo-graph")
        );
        let rationale = resp.rationale.unwrap();
        assert!(rationale.contains("rust-domain"), "rationale: {rationale}");
    }

    #[test]
    fn top_k_caps_and_orders_results() {
        let candidates: Vec<CandidateInfo> = (0..6)
            .map(|i| {
                cand(
                    &format!("skill:s{i}"),
                    &format!("shared token alpha beta i"),
                )
            })
            .collect();
        let resp = InProcessRules::default()
            .with_top_k(3)
            .decide(&DecisionRequest {
                task: "alpha beta shared".to_string(),
                tags: vec![],
                candidates,
            })
            .unwrap();
        assert_eq!(resp.selected.len(), 3);
    }

    #[test]
    fn empty_catalog_is_graceful() {
        let resp = InProcessRules::default()
            .decide(&DecisionRequest {
                task: "anything".to_string(),
                tags: vec![],
                candidates: vec![],
            })
            .unwrap();
        assert!(resp.selected.is_empty());
        assert!(resp.rationale.unwrap().contains("no candidate"));
    }

    #[test]
    fn composite_escalation_yields_weak_matches_instead_of_silence() {
        // End-to-end: matcher unsure → JevBackend(InProcessRules) proposes.
        let caps = vec![cap(
            "skill:db-tools",
            "SQL schema migration and database tooling helpers",
        )];
        let brain: Arc<dyn SelectionStrategy> =
            Arc::new(JevBackend::new(Arc::new(InProcessRules::default())));
        let comp = crate::decision::CompositeStrategy::new(TriggerMatcher::default())
            .with_escalation(brain, 0.5);
        let sel = comp
            .select(
                &ctx(
                    "refactor database migration scripts for staging environment pipeline rollout",
                ),
                &caps,
            )
            .unwrap();
        assert_eq!(sel.activate, vec!["skill:db-tools".to_string()]);
        assert!(sel.rationale.starts_with("escalated"));
    }

    #[test]
    fn parse_rules_handles_comments_blanks_and_lowercases() {
        let text = "# curated domains\n\nrust-dev | Cargo, Rust | CARGO,graph,dependency | 0.25\n";
        let rules = parse_rules(text).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].name, "rust-dev");
        assert_eq!(
            rules[0].keywords,
            vec!["cargo".to_string(), "rust".to_string()]
        );
        assert_eq!(
            rules[0].match_tokens,
            vec![
                "cargo".to_string(),
                "graph".to_string(),
                "dependency".to_string()
            ]
        );
        assert!((rules[0].boost - 0.25).abs() < f64::EPSILON);
    }

    #[test]
    fn parse_errors_carry_line_numbers() {
        let text = "# ok\nrust | a | b | 0.2\n\nbroken | only-two-fields\n";
        let err = parse_rules(text).unwrap_err();
        assert!(err.to_string().contains("line 4"), "got: {err}");
    }

    #[test]
    fn parse_rejects_bad_boosts_and_empty_lists() {
        for bad in ["0", "-0.5", "1.5", "abc"] {
            assert!(
                parse_rules(&format!("r | k | m | {bad}")).is_err(),
                "boost {bad} should fail"
            );
        }
        assert!(parse_rules("r |  | m | 0.2").is_err()); // empty keywords
        assert!(parse_rules("r | k | , | 0.2").is_err()); // empty match tokens
        assert!(parse_rules(" | k | m | 0.2").is_err()); // empty name
    }

    #[test]
    fn load_missing_file_is_empty() {
        let rules = load_rules(std::path::Path::new("definitely/not/here.conf")).unwrap();
        assert!(rules.is_empty());
    }

    #[test]
    fn seed_rules_conf_parses() {
        // The shipped seed file must always parse — guards curation edits.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../capability_picker/rules.conf");
        if path.exists() {
            let rules = load_rules(&path).unwrap();
            assert!(!rules.is_empty(), "seed rule set should not be empty");
            for r in &rules {
                assert!(!r.keywords.is_empty() && !r.match_tokens.is_empty());
            }
        }
    }
}
