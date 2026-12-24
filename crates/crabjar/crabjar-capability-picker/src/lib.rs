//! # crabjar-capability-picker
//!
//! On-demand activation/selection layer for skills and tools. Separates the *catalog*
//! (what exists — tool registry + SKILL.md files) from *activation* (what is ON for a
//! given task/session), so agents toggle capabilities on demand instead of
//! force-loading everything into context.
//!
//! This crate sits **above** [`crabjar_tool_registry`] and the skills ecosystem; it
//! projects them into a unified [`Capability`] model and never mutates either source.
//! See `specs/IMPLemented/CAPABILITY-PICKER-SPEC.md` for the full design (archived 2026-12-23).
//!
//! Usage telemetry (the flywheel's capture half) lives in [`usage`] and [`stats`]:
//! wire a [`usage::UsageSink`] via [`Picker::with_usage`] and every operation
//! boundary is recorded; see `specs/ACTIVE/SKILL-TELEMETRY-FLYWHEEL-SPEC.md`.
//!
//! ## Quick start
//!
//! ```no_run
//! use crabjar_capability_picker::{collect_all, ActivationStore, Picker, TaskContext, TriggerMatcher};
//! # fn demo(conn: &rusqlite::Connection, registry: &crabjar_tool_registry::ToolRegistry, skills_dir: &std::path::Path) -> crabjar_capability_picker::Result<()> {
//! let caps = collect_all(registry, skills_dir)?;
//! let store = ActivationStore::new(conn);
//! store.init()?;
//! let picker = Picker::new(caps, store, Box::new(TriggerMatcher::default()));
//!
//! let ctx = TaskContext {
//!     description: "reason about the Cargo.toml dependency graph".into(),
//!     tags: vec![],
//!     session_id: "session-1".into(),
//! };
//! let sel = picker.select(&ctx)?;
//! picker.apply(&ctx.session_id, &sel)?;
//! # Ok(())
//! # }
//! ```

pub mod activation;
pub mod capability;
pub mod decision;
pub mod error;
pub mod picker;
pub mod rules;
pub mod source;
pub mod stats;
pub mod strategy;
pub mod usage;

pub use activation::{ActivationSource, ActivationStore};
pub use capability::{Capability, CapabilityKind, Selection, TaskContext};
pub use decision::{
    CandidateInfo, CompositeStrategy, DEFAULT_ESCALATION_THRESHOLD, DecisionClient,
    DecisionRequest, DecisionResponse, JevBackend, default_strategy,
};
pub use error::{PickerError, Result};
pub use picker::Picker;
pub use rules::{DomainRule, InProcessRules, load_rules, parse_rules};
pub use source::{collect_all, collect_skill_capabilities, collect_tool_capabilities};
pub use stats::{
    CapabilityUsage, RuleEffectiveness, UsageStats, compute_stats, extract_fired_rules,
};
pub use strategy::{SelectionStrategy, TriggerMatcher};
pub use usage::{EventSource, EventType, SqliteUsageSink, UsageEvent, UsageSink};
