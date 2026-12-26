//! Swarm lifecycle: stall detection + `swarm_finish` (SWARM-BOARD-SPEC §4.3/§4.4, Phase C).
//!
//! # Stall detection
//!
//! [`SwarmMonitor::check_stalls`] checks every worker assigned to a swarm's
//! tasks (swarm scope ≡ goal id, spec §4.2) against heartbeat cadence and
//! resource-snapshot freshness ([`WorkerResources::is_fresh`]). A stale member
//! is *flagged* on the board: their most recent message is marked `stalled`.
//! The monitor is self-healing — re-running after a wake (heartbeat resumed)
//! clears the flag and reports the member as `resumed`.
//!
//! # `swarm_finish`
//!
//! Ends a run after verifier sign-off. riod slot allocations tagged with
//! purpose `swarm:<run-id>` (see [`swarm_purpose`]) are discovered via
//! `list_allocations` and released — riod's ledger is the source of truth for
//! allocations, so the conductor tracks no allocation table of its own. riod
//! interaction fails open (spec §4.4 + `RiodResourceChecker` philosophy):
//! release errors are reported, never fatal; a missing client skips release
//! but still closes the run on the board.

use chrono::Utc;
use riod_client::RiodClient;
use tracing::warn;

use crate::board_router::BoardRouter;
use crate::state_store::{BoardError, BoardMessage, BoardMessageStatus, BoardRole, StateStore};

/// One stall-detection pass configuration (pi-swarm `MonitorRules` parity,
/// spec §4.3 / Phase D.5). Defaults are pi-swarm's: 5min board silence, 60s
/// unread-mention staleness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StallConfig {
    /// Heartbeat / resource-snapshot freshness window (the original signal).
    pub max_age_secs: u64,
    /// Board silence while others wait flags a stall even with fresh
    /// heartbeats (pi-swarm `silentMs`).
    pub silent_secs: u64,
    /// Unread mentions older than this make a member a rewake candidate
    /// (pi-swarm `unreadMs`).
    pub unread_stale_secs: u64,
}

impl Default for StallConfig {
    fn default() -> Self {
        Self {
            max_age_secs: 300,
            silent_secs: 300,
            unread_stale_secs: 60,
        }
    }
}

/// Why a member was flagged stalled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StallReason {
    /// No heartbeat ever recorded.
    NoHeartbeat,
    /// Last heartbeat older than the max age window.
    HeartbeatStale,
    /// Heartbeat fresh but resource snapshot older than the window.
    SnapshotStale,
    /// Heartbeats fresh, but no board post for `silent_secs` while other
    /// members' latest posts @mention this one (pi-swarm board-silence signal,
    /// Phase D.5): alive but stuck on the coordination layer.
    BoardSilent,
}

/// A member flagged by the stall monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StalledMember {
    pub worker_id: String,
    pub name: String,
    /// Age of the triggering signal in seconds: heartbeat age for heartbeat
    /// reasons, board-post silence for [`StallReason::BoardSilent`]. `None` if
    /// never recorded (NoHeartbeat) or unmeasurable.
    pub age_secs: Option<i64>,
    pub reason: StallReason,
    /// Members blocked on this one (their latest posts @mention it) — populated
    /// for [`StallReason::BoardSilent`], empty otherwise.
    pub waiters: Vec<String>,
}

/// A member whose unread mentions went stale — the conductor should retry the
/// wake (pi-swarm `rewake`, Phase D.5). The monitor reports candidates; the
/// conductor layer decides the wake mechanism (spec §2.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewakeTarget {
    pub member: String,
    /// Number of unread posts addressed to the member.
    pub stale_unread: usize,
    /// Age in seconds of the oldest stale unread post.
    pub oldest_age_secs: i64,
}

/// Outcome of one stall-monitor pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StallReport {
    /// Members checked (workers assigned to the swarm's tasks).
    pub checked: usize,
    /// Members flagged stalled this pass.
    pub stalled: Vec<StalledMember>,
    /// Members whose stalled flag was cleared (heartbeat resumed). Only members
    /// with a board post can be flagged, so only those appear here — `resumed`
    /// is a board-state event, not a membership one.
    pub resumed: Vec<String>,
    /// Members with unread mentions older than the staleness window (rewake
    /// candidates): scanned across board senders and assigned workers — a
    /// member that never posted can still hold unread mentions (spec §2.3).
    pub rewake: Vec<RewakeTarget>,
}

/// Outcome of a `swarm_finish` call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FinishReport {
    /// Verifier sign-off was found (run may close).
    pub signed_off: bool,
    /// riod allocation ids released.
    pub released: Vec<String>,
    /// `(allocation_id, error)` pairs — release failures are non-fatal.
    pub release_errors: Vec<(String, String)>,
    /// Terminal board message id recording the run close, if posted.
    pub terminal_message_id: Option<String>,
}

/// Purpose tag convention linking riod allocations to a swarm run.
///
/// Allocate with `AllocateRequest::new(client_id, purpose).with_...(swarm_purpose(run_id))`
/// so [`swarm_finish`] can find and release exactly the run's slots.
#[must_use]
pub fn swarm_purpose(swarm_id: &str) -> String {
    format!("swarm:{swarm_id}")
}

/// Filter riod allocations to those tagged for a swarm run (pure, testable).
#[must_use]
pub fn allocations_for_swarm<'a>(
    allocations: &'a [riod_client::Allocation],
    swarm_id: &str,
) -> Vec<&'a riod_client::Allocation> {
    let purpose = swarm_purpose(swarm_id);
    allocations
        .iter()
        .filter(|a| a.purpose == purpose)
        .collect()
}

/// Stall monitor over a [`StateStore`].
pub struct SwarmMonitor<'a> {
    store: &'a StateStore,
}

impl<'a> SwarmMonitor<'a> {
    #[must_use]
    pub fn new(store: &'a StateStore) -> Self {
        Self { store }
    }

    /// One stall-detection pass over the swarm's assigned workers, with the
    /// original heartbeat-only config (compatibility wrapper).
    pub fn check_stalls(
        &self,
        swarm_id: &str,
        max_age_secs: u64,
    ) -> Result<StallReport, BoardError> {
        self.check_stalls_with_config(
            swarm_id,
            &StallConfig {
                max_age_secs,
                ..Default::default()
            },
        )
    }

    /// One stall-detection pass with full configuration (Phase D.5).
    ///
    /// Two stall signals per assigned worker: heartbeat/snapshot freshness
    /// (original), then board silence while others wait — a worker with fresh
    /// heartbeats but no post for `silent_secs` whose mention appears in other
    /// members' latest posts is stuck even if the process is alive. Flags are
    /// self-healing: a pass where neither signal fires clears a previous flag.
    /// After the worker loop, every board sender with unread mentions older
    /// than `unread_stale_secs` is reported as a rewake candidate.
    pub fn check_stalls_with_config(
        &self,
        swarm_id: &str,
        cfg: &StallConfig,
    ) -> Result<StallReport, BoardError> {
        let tasks = self.store.list_tasks_for_goal(swarm_id)?;
        let mut member_ids: Vec<String> = Vec::new();
        for task in &tasks {
            if let Some(wid) = &task.worker_id
                && !member_ids.contains(wid)
            {
                member_ids.push(wid.clone());
            }
        }

        let messages = self.store.all_messages(swarm_id)?;
        let router = BoardRouter::new(self.store);
        let mut report = StallReport {
            checked: member_ids.len(),
            ..Default::default()
        };

        for wid in &member_ids {
            let Some(worker) = self.store.get_worker(wid)? else {
                continue; // assigned to a deleted worker — nothing to monitor
            };
            let latest = latest_member_message(&messages, wid, &worker.name);

            // Signal 1: heartbeat / snapshot freshness.
            if let Some(reason) = self.classify(&worker, cfg.max_age_secs) {
                let age_secs = self
                    .store
                    .worker_last_heartbeat(wid)?
                    .map(|hb| Utc::now().signed_duration_since(hb).num_seconds());
                report.stalled.push(StalledMember {
                    worker_id: wid.clone(),
                    name: worker.name.clone(),
                    age_secs,
                    reason,
                    waiters: vec![],
                });
                // Flag on the board: latest message from this member → stalled.
                if let Some(msg) = latest
                    && msg.status != BoardMessageStatus::Stalled
                {
                    self.store.mark_stalled(&msg.id)?;
                }
                continue;
            }

            // Signal 2 (Phase D.5): board silence while others wait. Only
            // measurable for members that have posted at least once; a member
            // with no post history falls through to the rewake scan below.
            let silent_age = latest.and_then(post_age_secs);
            if silent_age
                .is_some_and(|age| age >= i64::try_from(cfg.silent_secs).unwrap_or(i64::MAX))
            {
                // Waiters resolve against both identities a worker posts under.
                let mut waiters = router.waiters_for(swarm_id, wid)?;
                for w in router.waiters_for(swarm_id, &worker.name)? {
                    if !waiters.contains(&w) {
                        waiters.push(w);
                    }
                }
                if !waiters.is_empty() {
                    report.stalled.push(StalledMember {
                        worker_id: wid.clone(),
                        name: worker.name.clone(),
                        age_secs: silent_age,
                        reason: StallReason::BoardSilent,
                        waiters,
                    });
                    if let Some(msg) = latest
                        && msg.status != BoardMessageStatus::Stalled
                    {
                        self.store.mark_stalled(&msg.id)?;
                    }
                    continue;
                }
            }

            // Fresh on both signals: if a previous pass flagged them, clear the
            // flag (wake resumed).
            if let Some(msg) = latest
                && msg.status == BoardMessageStatus::Stalled
            {
                self.store.mark_active(&msg.id)?;
                report.resumed.push(worker.name.clone());
            }
        }

        // Rewake scan: unread mentions gone stale. Candidates are board
        // senders plus assigned workers (by id and name) — a member that has
        // never posted can still hold unread mentions, and board members need
        // not be fleet workers (spec §2.3). The conductor decides the wake.
        let mut candidates: Vec<String> = self.store.distinct_senders(swarm_id)?;
        for wid in &member_ids {
            if !candidates.contains(wid) {
                candidates.push(wid.clone());
            }
            if let Ok(Some(worker)) = self.store.get_worker(wid)
                && !candidates.contains(&worker.name)
            {
                candidates.push(worker.name);
            }
        }
        for sender in candidates {
            let stale = router.stale_unread(swarm_id, &sender, cfg.unread_stale_secs)?;
            if let Some(oldest) = stale.iter().filter_map(post_age_secs).max() {
                report.rewake.push(RewakeTarget {
                    member: sender,
                    stale_unread: stale.len(),
                    oldest_age_secs: oldest,
                });
            }
        }

        Ok(report)
    }

    /// Classify a worker: `Some(reason)` if stalled, `None` if fresh.
    fn classify(
        &self,
        worker: &crate::state_store::Worker,
        max_age_secs: u64,
    ) -> Option<StallReason> {
        match self.store.worker_last_heartbeat(&worker.id).ok().flatten() {
            None => Some(StallReason::NoHeartbeat),
            Some(hb) => {
                let age = Utc::now().signed_duration_since(hb).num_seconds();
                let max_age = i64::try_from(max_age_secs).unwrap_or(i64::MAX);
                if age >= max_age {
                    Some(StallReason::HeartbeatStale)
                } else if let Some(res) = &worker.resources {
                    if res.is_fresh(max_age_secs) {
                        None
                    } else {
                        Some(StallReason::SnapshotStale)
                    }
                } else {
                    None
                }
            }
        }
    }
}

/// Latest message whose sender matches the worker's id or name.
fn latest_member_message<'a>(
    messages: &'a [BoardMessage],
    worker_id: &str,
    worker_name: &str,
) -> Option<&'a BoardMessage> {
    messages
        .iter()
        .rev()
        .find(|m| m.sender_id == worker_id || m.sender_id == worker_name)
}

/// Age of a board post in seconds; `None` if the timestamp is unparseable
/// (defensive — the store writes RFC3339).
fn post_age_secs(msg: &BoardMessage) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(&msg.timestamp)
        .ok()
        .map(|ts| {
            Utc::now()
                .signed_duration_since(ts.with_timezone(&Utc))
                .num_seconds()
        })
}

/// End a swarm run after verifier sign-off (spec §4.4).
///
/// Without sign-off: no side effects, `signed_off: false`. With sign-off:
/// release riod allocations tagged with the run's purpose (see
/// [`swarm_purpose`], when a client is provided), then post a terminal board
/// message recording the close. riod failures are collected in the report,
/// never fatal.
///
/// Each allocation is released with its *recorded owner* identity
/// (`Allocation::client_id`), not a single caller-supplied id: riod enforces
/// `allocation.client_id == client_id` on release, and swarm slots are
/// allocated by their workers under their own client ids. The purpose tag
/// already scopes cleanup to this run, so presenting the owner satisfies the
/// ownership check without conductor needing to own the allocation.
pub fn swarm_finish(
    store: &StateStore,
    swarm_id: &str,
    riod: Option<&RiodClient>,
) -> Result<FinishReport, BoardError> {
    let signoff = store.swarm_wait(swarm_id)?;
    let Some(signoff) = signoff else {
        return Ok(FinishReport::default()); // no sign-off — refuse cleanly
    };
    debug_assert!(signoff.role.can_sign_off());

    let mut report = FinishReport {
        signed_off: true,
        ..Default::default()
    };

    // Release phase (fail open): discover tagged allocations, release each.
    if let Some(client) = riod {
        match client.list_allocations() {
            Ok(allocations) => {
                for alloc in allocations_for_swarm(&allocations, swarm_id) {
                    // Release as the allocation's recorded owner: riod rejects a
                    // release whose client_id != allocation.client_id, and swarm
                    // slots are owned by their allocating workers.
                    match client.release(&alloc.id, &alloc.client_id) {
                        Ok(_) => report.released.push(alloc.id.clone()),
                        Err(e) => report
                            .release_errors
                            .push((alloc.id.clone(), e.to_string())),
                    }
                }
            }
            Err(e) => {
                warn!(
                    "swarm_finish: riod list_allocations failed for {swarm_id}: {e} — closing run without release"
                );
            }
        }
    }

    // Terminal record on the board (append-only ledger keeps the close auditable).
    let terminal = store.post_message(
        swarm_id,
        BoardRole::Coordinator,
        "conductor",
        &format!(
            "swarm_finish: run closed after verifier sign-off; {} allocation(s) released{}",
            report.released.len(),
            if report.release_errors.is_empty() {
                String::new()
            } else {
                format!(" ({} release error(s))", report.release_errors.len())
            }
        ),
        None,
    )?;
    report.terminal_message_id = Some(terminal.id);

    Ok(report)
}

#[cfg(test)]
#[path = "swarm_lifecycle_tests.rs"]
mod tests;
