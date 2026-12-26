//! Swarm board wake routing (SWARM-BOARD-SPEC §2.3, Phase B).
//!
//! A *wake* is the routing decision "this board post should re-activate these
//! members". The router never executes work itself — it resolves targets from
//! the board state and hands them to the conductor layer, which maps them onto
//! `assign_task` / heartbeat wakes (spec §2.3).
//!
//! # Scoping convention
//!
//! A swarm run is scoped by its goal: `swarm_id ≡ goal.id`, so a swarm's work
//! plan is `StateStore::list_tasks_for_goal(swarm_id)` and board messages for
//! the run are `read_board(swarm_id, ..)`. This keeps the board FK-free against
//! `tasks` while preserving the join path (spec §3).
//!
//! # Wake modes (spec §2.3)
//!
//! - [`WakeMode::Mention`] — parse `@name` tokens from the post text; wake each
//!   mentioned member (pi-swarm default). Mentions resolve against registered
//!   workers by name; unresolved names still yield a wake target (board members
//!   need not be fleet workers).
//! - [`WakeMode::Thread`] — whole-thread wake (Phase D.4): every distinct
//!   *other* sender in the same thread.
//! - [`WakeMode::Channel`] — broadcast: wake every distinct sender on the board
//!   for this swarm except the poster. Membership bootstraps from board history
//!   (no membership table in Phase B).

use chrono::Utc;

use crate::state_store::{BoardError, BoardMessage, BoardRole, StateStore};

/// How a board post resolves to wake targets (spec §2.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeMode {
    /// Route to `@mentioned` members parsed from the post text, plus explicit
    /// recipients (`to[]`, Phase D.3).
    Mention,
    /// Whole-thread wake (Phase D.4): every distinct other sender in the thread.
    Thread,
    /// Broadcast to all members who have posted to this swarm.
    Channel,
}

/// A resolved wake target: a member the conductor should re-activate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeTarget {
    /// Member identifier as it appears on the board (sender id or @mention name).
    pub member: String,
    /// Resolved fleet worker id, if the member matches a registered worker.
    pub worker_id: Option<String>,
    /// Which routing mode produced this target.
    pub mode: WakeMode,
}

/// A board post plus its computed wake targets.
#[derive(Debug, Clone)]
pub struct RoutedPost {
    /// The appended board message.
    pub message: BoardMessage,
    /// Members to wake as a result of this post.
    pub wakes: Vec<WakeTarget>,
}

/// Client-side post pacing (pi-swarm parity, spec §2.2): a minimum interval
/// between posts by the same sender and a per-sender post budget per run.
///
/// Enforced at the routing layer ([`BoardRouter::post_and_route`]); the raw
/// store path stays unpaced for system records (terminal close messages) and
/// migrations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacingLimits {
    /// Minimum seconds between posts by the same sender on one swarm.
    pub min_post_gap_secs: u64,
    /// Maximum total posts per sender per swarm run.
    pub max_posts_per_sender: usize,
}

impl Default for PacingLimits {
    fn default() -> Self {
        // pi-swarm defaults (spec §2.2): 5s gap, 40 posts per member.
        Self {
            min_post_gap_secs: 5,
            max_posts_per_sender: 40,
        }
    }
}

impl PacingLimits {
    /// No pacing — system records and fast-posting tests.
    #[must_use]
    pub const fn unlimited() -> Self {
        Self {
            min_post_gap_secs: 0,
            max_posts_per_sender: usize::MAX,
        }
    }
}

/// Strip fenced code blocks and inline code spans from post text (pi-swarm
/// parity, spec §2.2): a `@name` inside a snippet never wakes anyone.
///
/// Mirrors pi-swarm's `mentions.ts`: fenced ``` blocks are removed whole
/// (an unclosed fence eats to end of text), then single-backtick inline spans
/// per line. Unmatched backticks are kept as literal text.
fn strip_code(text: &str) -> String {
    // Pass 1: fenced blocks — pair up ``` occurrences in order; a trailing
    // unclosed fence consumes the rest (pi-swarm's `(```|$)` alternative).
    let mut unfenced = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        unfenced.push_str(&rest[..start]);
        match rest[start + 3..].find("```") {
            Some(end) => rest = &rest[start + 6 + end..],
            None => return unfenced, // unclosed fence: everything after is code
        }
    }
    unfenced.push_str(rest); // no more fences: the remainder is prose

    // Pass 2: inline spans — pair up single backticks within each line.
    let mut out = String::with_capacity(unfenced.len());
    for line in unfenced.split_inclusive('\n') {
        let mut rest = line;
        loop {
            let Some(start) = rest.find('`') else {
                out.push_str(rest);
                break;
            };
            out.push_str(&rest[..start]);
            match rest[start + 1..].find('`') {
                Some(end) => rest = &rest[start + 2 + end..],
                // Unmatched backtick: keep it and the (backtick-free) remainder.
                None => {
                    out.push_str(&rest[start..]);
                    break;
                }
            }
        }
    }
    out
}

/// Parse `@mention` tokens from post text.
///
/// A mention is `@` followed by `[A-Za-z0-9_-]+`, where the `@` sits at the
/// start of a whitespace-delimited token — so `email@host` does not parse as a
/// mention. Trailing sentence punctuation (`.,;:!?)`) is stripped from tokens
/// first, so `@bob,` and `(@bob)` still resolve. Duplicates are removed, first
/// occurrence wins.
///
/// Code is ignored before parsing (pi-swarm parity, spec §2.2): mentions inside
/// fenced or inline code never wake anyone — see [`strip_code`].
#[must_use]
pub fn parse_mentions(text: &str) -> Vec<String> {
    let prose = strip_code(text);
    let mut out: Vec<String> = Vec::new();
    for word in prose.split_whitespace() {
        let Some(rest) = word.strip_prefix('@') else {
            continue;
        };
        let rest = rest.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
        if rest.is_empty()
            || !rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            continue;
        }
        let name = rest.to_string();
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// Names a post is addressed to: parsed @mentions plus explicit recipients
/// (pi-swarm `to[]`, Phase D.3), deduplicated, mentions first. Code is already
/// stripped by [`parse_mentions`].
pub(crate) fn addressed_names(msg: &BoardMessage) -> Vec<String> {
    let mut out = parse_mentions(&msg.message);
    for name in &msg.recipients {
        if !out.contains(name) {
            out.push(name.clone());
        }
    }
    out
}

/// Board wake router over a [`StateStore`].
pub struct BoardRouter<'a> {
    pub(crate) store: &'a StateStore,
}

impl<'a> BoardRouter<'a> {
    #[must_use]
    pub fn new(store: &'a StateStore) -> Self {
        Self { store }
    }

    /// Append a message to the board and compute its wake targets in one step,
    /// enforcing default pi-swarm pacing limits (spec §2.2).
    pub fn post_and_route(
        &self,
        swarm_id: &str,
        role: BoardRole,
        sender_id: &str,
        message: &str,
        thread_id: Option<&str>,
        mode: WakeMode,
    ) -> Result<RoutedPost, BoardError> {
        self.post_and_route_with_limits(
            swarm_id,
            role,
            sender_id,
            message,
            thread_id,
            mode,
            &PacingLimits::default(),
        )
    }

    /// [`post_and_route`](Self::post_and_route) with explicit pacing limits.
    // 8 args: the routing call is positional by nature; repo precedent for
    // this pedantic lint is per-function allow (guard/concierge.rs).
    #[allow(clippy::too_many_arguments)]
    pub fn post_and_route_with_limits(
        &self,
        swarm_id: &str,
        role: BoardRole,
        sender_id: &str,
        message: &str,
        thread_id: Option<&str>,
        mode: WakeMode,
        limits: &PacingLimits,
    ) -> Result<RoutedPost, BoardError> {
        self.check_pacing(swarm_id, sender_id, limits)?;
        let msg = self
            .store
            .post_message(swarm_id, role, sender_id, message, thread_id)?;
        let wakes = self.route(&msg, mode)?;
        Ok(RoutedPost {
            message: msg,
            wakes,
        })
    }

    /// [`post_and_route`](Self::post_and_route) with explicit recipients
    /// (pi-swarm `to[]`, Phase D.3) and default pacing limits.
    // 8 args: the routing call is positional by nature; repo precedent for
    // this pedantic lint is per-function allow (guard/concierge.rs).
    #[allow(clippy::too_many_arguments)]
    pub fn post_and_route_to(
        &self,
        swarm_id: &str,
        role: BoardRole,
        sender_id: &str,
        message: &str,
        recipients: &[String],
        thread_id: Option<&str>,
        mode: WakeMode,
    ) -> Result<RoutedPost, BoardError> {
        self.check_pacing(swarm_id, sender_id, &PacingLimits::default())?;
        let msg = self.store.post_message_with_recipients(
            swarm_id, role, sender_id, message, recipients, thread_id,
        )?;
        let wakes = self.route(&msg, mode)?;
        Ok(RoutedPost {
            message: msg,
            wakes,
        })
    }

    /// Reject posts violating the sender's gap or budget (pi-swarm
    /// `minPostGapS`/`maxPosts`). Per-sender, per-swarm.
    fn check_pacing(
        &self,
        swarm_id: &str,
        sender_id: &str,
        limits: &PacingLimits,
    ) -> Result<(), BoardError> {
        let (count, last_post) = self.store.sender_pacing_stats(swarm_id, sender_id)?;
        if count >= limits.max_posts_per_sender {
            return Err(BoardError::MaxPostsExceeded {
                limit: limits.max_posts_per_sender,
            });
        }
        if limits.min_post_gap_secs > 0
            && let Some(last) = last_post
        {
            let elapsed = Utc::now().signed_duration_since(last).num_seconds();
            let gap = i64::try_from(limits.min_post_gap_secs).unwrap_or(i64::MAX);
            if elapsed < gap {
                return Err(BoardError::PostTooSoon {
                    retry_after_secs: u64::try_from(gap - elapsed.max(0)).unwrap_or(u64::MAX),
                });
            }
        }
        Ok(())
    }

    /// Resolve wake targets for an already-posted message under the given mode.
    ///
    /// Explicit recipients (pi-swarm `to[]`, Phase D.3) are orthogonal to wake
    /// rules: they join the mode's target set in every mode, deduplicated.
    pub fn route(&self, msg: &BoardMessage, mode: WakeMode) -> Result<Vec<WakeTarget>, BoardError> {
        let mut wakes = match mode {
            WakeMode::Mention => self.route_mention(msg),
            WakeMode::Thread => self.route_thread(msg),
            WakeMode::Channel => self.route_channel(msg),
        }?;
        for name in addressed_names(msg) {
            if !wakes.iter().any(|w| w.member == name) {
                wakes.push(WakeTarget {
                    worker_id: self.resolve_worker(&name),
                    member: name,
                    mode,
                });
            }
        }
        Ok(wakes)
    }

    fn route_mention(&self, msg: &BoardMessage) -> Result<Vec<WakeTarget>, BoardError> {
        addressed_names(msg)
            .into_iter()
            .map(|name| {
                Ok(WakeTarget {
                    worker_id: self.resolve_worker(&name),
                    member: name,
                    mode: WakeMode::Mention,
                })
            })
            .collect()
    }

    fn route_thread(&self, msg: &BoardMessage) -> Result<Vec<WakeTarget>, BoardError> {
        let Some(thread_id) = &msg.thread_id else {
            return Ok(vec![]); // not a thread reply — nothing to wake
        };
        let thread = self.store.thread_messages(&msg.swarm_id, thread_id)?;
        // Whole-thread wake (Phase D.4, pi-swarm parity): every distinct other
        // sender in the thread, not just the most recent one.
        let mut members: Vec<String> = Vec::new();
        for m in thread
            .iter()
            .filter(|m| m.id != msg.id && m.sender_id != msg.sender_id)
        {
            if !members.contains(&m.sender_id) {
                members.push(m.sender_id.clone());
            }
        }
        Ok(members
            .into_iter()
            .map(|member| WakeTarget {
                worker_id: self.resolve_worker(&member),
                member,
                mode: WakeMode::Thread,
            })
            .collect())
    }

    fn route_channel(&self, msg: &BoardMessage) -> Result<Vec<WakeTarget>, BoardError> {
        let senders = self.store.distinct_senders(&msg.swarm_id)?;
        Ok(senders
            .into_iter()
            .filter(|s| s != &msg.sender_id)
            .map(|member| WakeTarget {
                worker_id: self.resolve_worker(&member),
                member,
                mode: WakeMode::Channel,
            })
            .collect())
    }

    /// Resolve a board identifier to a registered fleet worker id.
    ///
    /// Tries worker id first, then worker name — board senders are stored as
    /// opaque strings and may be either.
    pub(crate) fn resolve_worker(&self, id_or_name: &str) -> Option<String> {
        if let Ok(Some(w)) = self.store.get_worker(id_or_name) {
            return Some(w.id);
        }
        self.store
            .get_worker_by_name(id_or_name)
            .ok()
            .flatten()
            .map(|w| w.id)
    }
}

#[cfg(test)]
#[path = "board_router_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "board_code_strip_tests.rs"]
mod code_strip_tests;

#[cfg(test)]
#[path = "board_cursors_tests.rs"]
mod cursors_tests;

#[cfg(test)]
#[path = "board_recipients_tests.rs"]
mod recipients_tests;
