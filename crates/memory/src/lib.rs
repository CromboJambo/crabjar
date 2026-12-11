pub mod context;
pub mod error;
pub mod habitat;
pub mod lineage;
pub mod loss_accounting;
pub mod models;
pub mod observer;
pub mod schema;
pub mod session_search;
pub mod state_docs;
pub mod store;
pub mod waypoints; // FTS5 session search index (moved from root crabjar lib so runtime layers can use it)

pub use context::{
    ContextBudget, ContextError, ContextFragment, ContextFragmentBuilder, ContextQueryResult,
    DEFAULT_CONTEXT_BUDGET, MAX_TOKENS_PER_FRAGMENT, P0_ALERT_TOKENS, estimate_tokens,
};
pub use error::{Error, Result};
pub use models::{EventKind, Evidence, KnowledgeEntry, KnowledgeKind, KnowledgeRow, Source};
pub use state_docs::StateDocQuerier;
pub use state_docs::models::{
    Annotation, CodeBlock, ConfidenceAssessment, DocMetadata, Section, Table,
};
pub use store::Store;
pub use waypoints::{SqliteWaypointNavigator, Waypoint, WaypointCategory, WaypointId};
