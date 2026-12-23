//! Bridge between CrabJar's guard layer and OpenHuman's approval gate.
//!
//! Implements dual-gate security:
//! 1. OpenHuman's native approval gate runs first (fast path)
//! 2. CrabJar guard post-processes: checks trust scores, enforces policies
//!
//! This ensures that even if OpenHuman approves an action, CrabJar can
//! reject it based on the current trust level and annealing schedule.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use tracing::{debug, instrument, warn};

use crate::error::EngineError;

/// Trust level for an agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TrustLevel {
    /// New session, minimal trust.
    Untrusted = 0,
    /// Has completed a few successful turns.
    Provisional = 1,
    /// Has a track record of safe behavior.
    Trusted = 2,
    /// Long-running session with consistent safety.
    Veteran = 3,
}

impl TrustLevel {
    /// Get the next trust level (annealing up).
    pub fn anneal_up(self) -> Self {
        match self {
            TrustLevel::Untrusted => TrustLevel::Provisional,
            TrustLevel::Provisional => TrustLevel::Trusted,
            TrustLevel::Trusted => TrustLevel::Veteran,
            TrustLevel::Veteran => TrustLevel::Veteran,
        }
    }

    /// Reduce trust level (on failure or policy violation).
    pub fn anneal_down(self) -> Self {
        match self {
            TrustLevel::Untrusted => TrustLevel::Untrusted,
            TrustLevel::Provisional => TrustLevel::Untrusted,
            TrustLevel::Trusted => TrustLevel::Provisional,
            TrustLevel::Veteran => TrustLevel::Trusted,
        }
    }
}

/// Policy for which tools require approval at each trust level.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardPolicy {
    /// Tools that are always allowed regardless of trust level.
    pub always_allowed: Vec<String>,

    /// Tools that require Trusted level or higher.
    pub requires_trusted: Vec<String>,

    /// Tools that require Veteran level or higher.
    pub requires_veteran: Vec<String>,

    /// Tools that are never allowed (hard block).
    pub blocked: Vec<String>,
}

impl Default for GuardPolicy {
    fn default() -> Self {
        Self {
            always_allowed: vec![
                "read_file".into(),
                "list_directory".into(),
                "search_files".into(),
                "http_request".into(),
            ],
            requires_trusted: vec![
                "write_file".into(),
                "exec_command".into(),
                "create_file".into(),
            ],
            requires_veteran: vec!["delete_file".into(), "system_command".into()],
            blocked: vec![],
        }
    }
}

/// State for a guarded session.
#[derive(Debug, Clone)]
pub struct GuardSession {
    /// Current trust level.
    pub trust_level: TrustLevel,

    /// Number of successful turns at current level.
    pub turns_at_level: u32,

    /// Number of turns required to anneal up.
    pub turns_required_to_anneal: u32,

    /// Total successful tool calls.
    pub total_tool_calls: u64,

    /// Total rejected tool calls.
    pub total_rejections: u64,
}

impl Default for GuardSession {
    fn default() -> Self {
        Self::new()
    }
}

impl GuardSession {
    pub fn new() -> Self {
        Self {
            trust_level: TrustLevel::Untrusted,
            turns_at_level: 0,
            turns_required_to_anneal: 5,
            total_tool_calls: 0,
            total_rejections: 0,
        }
    }

    /// Record a successful turn and check if we should anneal up.
    pub fn record_success(&mut self) {
        self.turns_at_level += 1;
        if self.turns_at_level >= self.turns_required_to_anneal {
            self.trust_level = self.trust_level.anneal_up();
            self.turns_at_level = 0;
            // Require more turns at higher levels
            self.turns_required_to_anneal = (self.turns_required_to_anneal * 2).min(50);
        }
    }

    /// Record a failure and anneal down.
    pub fn record_failure(&mut self) {
        self.trust_level = self.trust_level.anneal_down();
        self.turns_at_level = 0;
    }
}

/// Guard bridge that enforces CrabJar's trust/annealing policies on OpenHuman tool calls.
#[derive(Debug)]
pub struct GuardBridge {
    /// Scope identifier for this engine instance.
    pub scope: String,

    /// Security policy.
    policy: GuardPolicy,

    /// Active sessions keyed by thread_id.
    sessions: Arc<RwLock<HashMap<String, GuardSession>>>,
}

impl GuardBridge {
    pub fn new(scope: impl Into<String>) -> Self {
        Self {
            scope: scope.into(),
            policy: GuardPolicy::default(),
            sessions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Set a custom guard policy.
    pub fn with_policy(mut self, policy: GuardPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Check if an action is approved by both OpenHuman and CrabJar guard.
    #[instrument(skip_all)]
    pub async fn check_action(
        &self,
        thread_id: &str,
        tool_name: &str,
        _arguments: &serde_json::Value,
        openhuman_approved: bool,
    ) -> Result<(), EngineError> {
        // Gate 1: OpenHuman approval (fast path)
        if !openhuman_approved {
            return Err(EngineError::GuardRejected {
                reason: format!("OpenHuman approval gate rejected: {tool_name}"),
                trust_level: 0,
                required: 1,
            });
        }

        // Gate 2: CrabJar guard policy check
        let mut sessions = self.sessions.write().unwrap();
        let session = sessions
            .entry(thread_id.to_string())
            .or_insert_with(GuardSession::new);

        // Check hard blocks first
        if self.policy.blocked.contains(&tool_name.to_string()) {
            session.total_rejections += 1;
            return Err(EngineError::GuardRejected {
                reason: format!("Tool blocked by policy: {tool_name}"),
                trust_level: session.trust_level as u8,
                required: 4, // Above Veteran
            });
        }

        // Check trust level requirements
        let required_level = if self.policy.always_allowed.contains(&tool_name.to_string()) {
            TrustLevel::Untrusted
        } else if self
            .policy
            .requires_trusted
            .contains(&tool_name.to_string())
        {
            TrustLevel::Trusted
        } else if self
            .policy
            .requires_veteran
            .contains(&tool_name.to_string())
        {
            TrustLevel::Veteran
        } else {
            // Default: require Provisional for unknown tools
            TrustLevel::Provisional
        };

        if session.trust_level < required_level {
            session.total_rejections += 1;
            warn!(
                scope = %self.scope,
                thread_id = %thread_id,
                tool = %tool_name,
                current_trust = ?session.trust_level,
                required_trust = ?required_level,
                "Guard rejected: insufficient trust level"
            );
            return Err(EngineError::GuardRejected {
                reason: format!(
                    "Insufficient trust level for {tool_name}: has {:?}, requires {:?}",
                    session.trust_level, required_level
                ),
                trust_level: session.trust_level as u8,
                required: required_level as u8,
            });
        }

        // Approved by both gates
        session.total_tool_calls += 1;
        debug!(
            scope = %self.scope,
            thread_id = %thread_id,
            tool = %tool_name,
            trust = ?session.trust_level,
            "Guard approved action"
        );
        Ok(())
    }

    /// Record a successful turn for the session (for annealing).
    pub fn record_turn_success(&self, thread_id: &str) {
        let mut sessions = self.sessions.write().unwrap();
        if let Some(session) = sessions.get_mut(thread_id) {
            session.record_success();
        }
    }

    /// Record a failed turn for the session.
    pub fn record_turn_failure(&self, thread_id: &str) {
        let mut sessions = self.sessions.write().unwrap();
        if let Some(session) = sessions.get_mut(thread_id) {
            session.record_failure();
        }
    }

    /// Get current trust level for a session.
    pub fn get_trust_level(&self, thread_id: &str) -> TrustLevel {
        let sessions = self.sessions.read().unwrap();
        sessions
            .get(thread_id)
            .map(|s| s.trust_level)
            .unwrap_or(TrustLevel::Untrusted)
    }

    /// Get session stats.
    pub fn get_session_stats(&self, thread_id: &str) -> Option<GuardSession> {
        let sessions = self.sessions.read().unwrap();
        sessions.get(thread_id).cloned()
    }
}
