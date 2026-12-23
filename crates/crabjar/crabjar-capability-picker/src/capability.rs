//! Capability model — the unified, toggleable unit (a skill surface or a tool surface).
//!
//! Capabilities are *projected* from existing sources (SKILL.md files, the tool
//! registry); this crate holds no independent copy of skill/tool definitions.

use serde::{Deserialize, Serialize};

/// Whether a capability originates from a skill or a standalone tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CapabilityKind {
    /// A skill surface (from `.agents/skills/*/SKILL.md`).
    Skill,
    /// A registered tool (from the tool registry catalog).
    Tool,
}

/// A toggleable capability: either a skill surface or a registered tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capability {
    /// Stable identifier (`skill:<name>` or `tool:<name>`).
    pub id: String,
    /// Human-readable name.
    pub name: String,
    /// Skill or tool.
    pub kind: CapabilityKind,
    /// Description — the primary matching signal for skill capabilities.
    pub description: String,
    /// Trigger phrases (from SKILL.md frontmatter when present; rare today).
    pub triggers: Vec<String>,
    /// Tags (best-effort from frontmatter metadata; mostly empty today).
    pub tags: Vec<String>,
    /// Originating source (`skills-dir` or `tool-registry`).
    pub origin: String,
    /// Execution policy: `low_risk` | `medium_risk` | `high_risk`.
    pub execution_policy: String,
    /// Trust layer (0-4); higher is more trusted.
    pub trust_layer: u32,
}

impl Capability {
    /// Lowercased text used for matching: name + description + triggers + tags.
    #[must_use]
    pub fn match_text(&self) -> String {
        let mut parts = vec![self.name.clone(), self.description.clone()];
        parts.extend(self.triggers.iter().cloned());
        parts.extend(self.tags.iter().cloned());
        parts.join(" ").to_lowercase()
    }

    /// Meaningful tokens of [`Capability::match_text`], for overlap scoring.
    #[must_use]
    pub fn tokens(&self) -> Vec<String> {
        tokenize(&self.match_text())
    }
}

/// Split text into lowercase alphanumeric tokens (length >= 2), dropping stopwords.
#[must_use]
pub fn tokenize(text: &str) -> Vec<String> {
    const STOPWORDS: &[&str] = &[
        "the", "a", "an", "and", "or", "of", "to", "in", "for", "on", "with", "is", "are", "when",
        "use", "this", "that", "it", "as", "at", "by", "from", "be", "you", "your", "if", "but",
        "not", "all", "any", "can", "will", "needs", "need", "asks", "asked",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|t| t.len() >= 2 && !STOPWORDS.contains(&t.as_str()))
        .collect()
}

/// Input to the picker: what the agent is trying to do.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskContext {
    /// Natural-language task description.
    pub description: String,
    /// Optional explicit tags hinting at needed capabilities.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Session this selection applies to.
    pub session_id: String,
}

/// A proposed (or applied) set of activation changes for a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Selection {
    /// Capability ids to activate.
    pub activate: Vec<String>,
    /// Capability ids to deactivate.
    pub deactivate: Vec<String>,
    /// Human-readable rationale (for telemetry/audit).
    pub rationale: String,
    /// Confidence in the selection (0.0-1.0); top match score for the default strategy.
    pub confidence: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_drops_stopwords_and_short_tokens() {
        let toks = tokenize("Use this skill when you need to reason about Cargo.toml");
        assert!(toks.contains(&"cargo".to_string()));
        assert!(toks.contains(&"toml".to_string()));
        assert!(toks.contains(&"reason".to_string()));
        assert!(!toks.contains(&"this".to_string())); // stopword
        assert!(!toks.contains(&"when".to_string())); // stopword
        assert!(!toks.iter().any(|t| t.len() < 2));
    }

    #[test]
    fn match_text_is_lowercase_and_includes_all_signals() {
        let cap = Capability {
            id: "skill:x".into(),
            name: "Cargo-Graph".into(),
            kind: CapabilityKind::Skill,
            description: "Dependency analysis".into(),
            triggers: vec!["cargo audit".into()],
            tags: vec!["rust".into()],
            origin: "skills-dir".into(),
            execution_policy: "low_risk".into(),
            trust_layer: 3,
        };
        let mt = cap.match_text();
        assert!(mt.contains("cargo-graph"));
        assert!(mt.contains("dependency analysis"));
        assert!(mt.contains("cargo audit"));
        assert!(mt.contains("rust"));
    }

    #[test]
    fn capability_kind_serializes_lowercase() {
        assert_eq!(
            serde_json::to_string(&CapabilityKind::Skill).unwrap(),
            "\"skill\""
        );
        assert_eq!(
            serde_json::to_string(&CapabilityKind::Tool).unwrap(),
            "\"tool\""
        );
    }
}
