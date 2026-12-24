//! Usage analysis — deterministic SQL + string math over captured events.
//!
//! No LLM in the measurement path (spec §1 principle 3): stats answer what was
//! proposed/applied/activated, which rules actually helped (fired-vs-applied
//! correlation), and which capabilities have zero usage in the window (trim
//! candidates). Every curation act should cite a stats output as evidence.

use crate::error::Result;
use crate::usage::{has_schema, init_schema};
use rusqlite::{Connection, params};
use std::collections::HashMap;

/// Per-capability usage counts within the analysis window.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct CapabilityUsage {
    /// Capability id (`skill:<name>` / `tool:<name>`).
    pub capability_id: String,
    /// Times proposed (selection suggested it).
    pub proposed: u64,
    /// Times applied (selection committed).
    pub applied: u64,
    /// Times explicitly activated.
    pub activated: u64,
    /// Times explicitly deactivated.
    pub deactivated: u64,
    /// Most recent event timestamp touching this capability (RFC3339).
    pub last_used: Option<String>,
}

/// Rule-effectiveness row: how often a rule fired and whether the fire
/// correlated with an applied selection in the same session.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RuleEffectiveness {
    /// Rule name as it appears in `rules fired:` rationale segments.
    pub rule: String,
    /// Sessions where the rule fired (proposed or applied event).
    pub fires: u64,
    /// Fires that correlated with an *applied* event in the same session.
    pub correlated_applies: u64,
}

/// Full stats report for one analysis window.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct UsageStats {
    /// Inclusive lower bound of the window (RFC3339), when `--since` was given.
    pub since: Option<String>,
    /// Session filter, when `--session` was given.
    pub session: Option<String>,
    /// Total events in the window (after filters).
    pub event_count: u64,
    /// Distinct sessions touched in the window.
    pub session_count: u64,
    /// Per-capability counts, sorted by capability id.
    pub capabilities: Vec<CapabilityUsage>,
    /// Rule effectiveness rows, sorted by fires descending then rule name.
    pub rules: Vec<RuleEffectiveness>,
    /// Capability ids with zero events in the window (trim-batch input).
    pub zero_usage: Vec<String>,
}

/// Extract rule names from a rationale's `rules fired:` segment.
///
/// The rules brain appends `; rules fired: a, b` to its rationale (see
/// `rules.rs`); this recovers the list for correlation analysis. Returns an
/// empty vec when the segment is absent.
#[must_use]
pub fn extract_fired_rules(rationale: &str) -> Vec<String> {
    const MARKER: &str = "rules fired:";
    let Some(idx) = rationale.find(MARKER) else {
        return Vec::new();
    };
    let segment = &rationale[idx + MARKER.len()..];
    // The fired list runs to the end of the rationale (or the next `;` segment).
    let list = segment.split(';').next().unwrap_or("");
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Compute the usage stats report over `conn`'s `usage_events` table.
///
/// - `since`: inclusive RFC3339 lower bound (`None` = all time).
/// - `session`: restrict to one session id (`None` = all sessions).
/// - `known_ids`: the full catalog; ids with zero events land in `zero_usage`.
///   Pass an empty vec to skip the zero-usage report.
///
/// Missing schema is treated as an empty window (capture never ran), not an
/// error — stats must work on a fresh DB.
pub fn compute_stats(
    conn: &Connection,
    since: Option<&str>,
    session: Option<&str>,
    known_ids: &[String],
) -> Result<UsageStats> {
    if !has_schema(conn)? {
        return Ok(UsageStats {
            since: since.map(str::to_string),
            session: session.map(str::to_string),
            zero_usage: known_ids.to_vec(),
            ..Default::default()
        });
    }
    init_schema(conn)?; // idempotent; keeps index drift impossible

    let mut where_clauses = Vec::new();
    if since.is_some() {
        where_clauses.push("timestamp >= ?1");
    }
    if session.is_some() {
        where_clauses.push(if since.is_some() {
            "session_id = ?2"
        } else {
            "session_id = ?1"
        });
    }
    let where_sql = if where_clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", where_clauses.join(" AND "))
    };

    // --- per-capability counts (batch rows: explode the ids JSON in SQL) ---
    let mut cap_map: HashMap<String, CapabilityUsage> = HashMap::new();
    {
        let sql = format!(
            "SELECT je.value AS cap_id, ue.event_type, count(*) AS n, max(ue.timestamp) AS last_ts
             FROM usage_events ue, json_each(ue.capability_ids) je
             {where_sql}
             GROUP BY je.value, ue.event_type"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = if let (Some(s), Some(sess)) = (since, session) {
            stmt.query(params![s, sess])?
        } else if let Some(s) = since {
            stmt.query(params![s])?
        } else if let Some(sess) = session {
            stmt.query(params![sess])?
        } else {
            stmt.query([])?
        };
        loop {
            let row = match rows.next() {
                Ok(Some(r)) => r,
                Ok(None) => break,
                Err(e) => return Err(e.into()),
            };
            let cap_id: String = row.get(0)?;
            let event_type: String = row.get(1)?;
            let n: i64 = row.get(2)?;
            let last_ts: Option<String> = row.get(3)?;
            let entry = cap_map
                .entry(cap_id.clone())
                .or_insert_with(|| CapabilityUsage {
                    capability_id: cap_id,
                    ..Default::default()
                });
            match event_type.as_str() {
                "proposed" => entry.proposed += n as u64,
                "applied" => entry.applied += n as u64,
                "activated" => entry.activated += n as u64,
                "deactivated" => entry.deactivated += n as u64,
                _ => {} // unknown event types are ignored, not fatal
            }
            // Fixed-format RFC3339 → lexicographic max is the chronological max.
            if let Some(ts) =
                last_ts.filter(|ts| entry.last_used.as_deref().is_none_or(|t| ts.as_str() > t))
            {
                entry.last_used = Some(ts);
            }
        }
    }

    // --- totals ---
    let (event_count, session_count): (i64, i64) = {
        let sql =
            format!("SELECT count(*), count(DISTINCT session_id) FROM usage_events{where_sql}");
        let mut stmt = conn.prepare(&sql)?;
        let row = if let (Some(s), Some(sess)) = (since, session) {
            stmt.query_row(params![s, sess], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
        } else if let Some(s) = since {
            stmt.query_row(params![s], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
        } else if let Some(sess) = session {
            stmt.query_row(params![sess], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
        } else {
            stmt.query_row([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
        }?;
        (row.0, row.1)
    };

    // --- rule effectiveness: fired-vs-applied correlation per session ---
    let mut rules: HashMap<String, RuleEffectiveness> = HashMap::new();
    {
        // Correlation anchor: sessions with an applied event inside the window.
        // Conditions are AND-joined (the base WHERE already pins event_type).
        let mut conds = vec!["event_type = 'applied'".to_string()];
        if since.is_some() {
            conds.push("timestamp >= ?1".to_string());
        }
        if session.is_some() {
            conds.push(if since.is_some() {
                "session_id = ?2".to_string()
            } else {
                "session_id = ?1".to_string()
            });
        }
        let sql2 = format!(
            "SELECT DISTINCT session_id FROM usage_events WHERE {}",
            conds.join(" AND ")
        );
        let mut session_applied: HashMap<String, bool> = HashMap::new();
        {
            let mut stmt2 = conn.prepare(&sql2)?;
            let mut rows2 = if let (Some(s), Some(sess)) = (since, session) {
                stmt2.query(params![s, sess])?
            } else if let Some(s) = since {
                stmt2.query(params![s])?
            } else if let Some(sess) = session {
                stmt2.query(params![sess])?
            } else {
                stmt2.query([])?
            };
            loop {
                let row = match rows2.next() {
                    Ok(Some(r)) => r,
                    Ok(None) => break,
                    Err(e) => return Err(e.into()),
                };
                session_applied.insert(row.get::<_, String>(0)?, true);
            }
        }

        // Fires: any event whose rationale carries `rules fired:`.
        let sql = format!("SELECT ue.session_id, ue.rationale FROM usage_events ue{where_sql}");
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = if let (Some(s), Some(sess)) = (since, session) {
            stmt.query(params![s, sess])?
        } else if let Some(s) = since {
            stmt.query(params![s])?
        } else if let Some(sess) = session {
            stmt.query(params![sess])?
        } else {
            stmt.query([])?
        };
        loop {
            let row = match rows.next() {
                Ok(Some(r)) => r,
                Ok(None) => break,
                Err(e) => return Err(e.into()),
            };
            let sess: String = row.get(0)?;
            let rationale: Option<String> = row.get(1)?;
            let Some(rat) = rationale else { continue };
            for rule in extract_fired_rules(&rat) {
                let entry = rules.entry(rule).or_insert_with(|| RuleEffectiveness {
                    rule: String::new(),
                    fires: 0,
                    correlated_applies: 0,
                });
                entry.fires += 1;
                if session_applied.contains_key(&sess) {
                    entry.correlated_applies += 1;
                }
            }
        }
    }

    let mut capabilities: Vec<CapabilityUsage> = cap_map.into_values().collect();
    capabilities.sort_by(|a, b| a.capability_id.cmp(&b.capability_id));

    // The map key is authoritative for the rule name; sync it onto each row
    // so the serialized `rule` field can never drift from the key.
    let mut rule_rows: Vec<RuleEffectiveness> = rules
        .into_iter()
        .map(|(name, mut row)| {
            row.rule = name;
            row
        })
        .collect();
    rule_rows.sort_by(|a, b| b.fires.cmp(&a.fires).then_with(|| a.rule.cmp(&b.rule)));

    let used: HashMap<&str, ()> = capabilities
        .iter()
        .map(|c| (c.capability_id.as_str(), ()))
        .collect();
    let zero_usage: Vec<String> = known_ids
        .iter()
        .filter(|id| !used.contains_key(id.as_str()))
        .cloned()
        .collect();

    Ok(UsageStats {
        since: since.map(str::to_string),
        session: session.map(str::to_string),
        event_count: event_count as u64,
        session_count: session_count as u64,
        capabilities,
        rules: rule_rows,
        zero_usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{EventSource, EventType, SqliteUsageSink, UsageEvent, UsageSink};

    fn event(
        ts: &str,
        session: &str,
        etype: EventType,
        ids: &[&str],
        rationale: Option<&str>,
    ) -> UsageEvent {
        UsageEvent {
            timestamp: ts.to_string(),
            session_id: session.to_string(),
            event_type: etype,
            source: EventSource::Cli,
            capability_ids: ids.iter().map(|s| s.to_string()).collect(),
            task_digest: None,
            rationale: rationale.map(str::to_string),
        }
    }

    fn seeded_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        let sink = SqliteUsageSink::new(&conn).unwrap();
        // s1: cargo-graph proposed + applied, rule fired and correlated.
        sink.record(&event(
            "2026-12-20T10:00:00Z",
            "s1",
            EventType::Proposed,
            &["skill:cargo-graph"],
            Some("rules brain: top 1 of 3 (best 0.55); rules fired: cargo-graph"),
        ))
        .unwrap();
        sink.record(&event(
            "2026-12-20T10:00:01Z",
            "s1",
            EventType::Applied,
            &["skill:cargo-graph"],
            Some("rules brain: top 1 of 3 (best 0.55); rules fired: cargo-graph"),
        ))
        .unwrap();
        // s2: cooking proposed only — rule fired but never applied (curation candidate).
        sink.record(&event(
            "2026-12-21T09:00:00Z",
            "s2",
            EventType::Proposed,
            &["skill:cooking"],
            Some("rules brain: top 1 of 3 (best 0.50); rules fired: cooking"),
        ))
        .unwrap();
        // s2: guard activated manually, no rationale.
        sink.record(&event(
            "2026-12-21T09:05:00Z",
            "s2",
            EventType::Activated,
            &["tool:guard"],
            None,
        ))
        .unwrap();
        conn
    }

    #[test]
    fn stats_counts_per_capability_and_type() {
        let conn = seeded_conn();
        let stats = compute_stats(&conn, None, None, &[]).unwrap();
        assert_eq!(stats.event_count, 4);
        assert_eq!(stats.session_count, 2);

        let cargo = stats
            .capabilities
            .iter()
            .find(|c| c.capability_id == "skill:cargo-graph")
            .unwrap();
        assert_eq!(cargo.proposed, 1);
        assert_eq!(cargo.applied, 1);
        assert_eq!(cargo.last_used.as_deref(), Some("2026-12-20T10:00:01Z"));

        let cooking = stats
            .capabilities
            .iter()
            .find(|c| c.capability_id == "skill:cooking")
            .unwrap();
        assert_eq!(cooking.proposed, 1);
        assert_eq!(cooking.applied, 0);
    }

    #[test]
    fn rule_effectiveness_correlates_fires_with_applies() {
        let conn = seeded_conn();
        let stats = compute_stats(&conn, None, None, &[]).unwrap();
        // cargo-graph fired twice (proposed + applied rows), both in a session
        // that applied → fully correlated.
        let cargo = stats
            .rules
            .iter()
            .find(|r| r.rule == "cargo-graph")
            .unwrap();
        assert_eq!(cargo.fires, 2);
        assert_eq!(cargo.correlated_applies, 2);
        // cooking fired once in a session with no apply → zero correlation:
        // exactly the curation-candidate class from spec §4.
        let cooking = stats.rules.iter().find(|r| r.rule == "cooking").unwrap();
        assert_eq!(cooking.fires, 1);
        assert_eq!(cooking.correlated_applies, 0);
    }

    #[test]
    fn since_window_filters_events() {
        let conn = seeded_conn();
        let stats = compute_stats(&conn, Some("2026-12-21T00:00:00Z"), None, &[]).unwrap();
        assert_eq!(stats.event_count, 2); // only s2 events
        assert_eq!(stats.session_count, 1);
        assert!(
            stats
                .capabilities
                .iter()
                .all(|c| c.capability_id != "skill:cargo-graph")
        );
    }

    #[test]
    fn session_filter_restricts_scope() {
        let conn = seeded_conn();
        let stats = compute_stats(&conn, None, Some("s1"), &[]).unwrap();
        assert_eq!(stats.event_count, 2);
        assert_eq!(stats.session_count, 1);
        assert_eq!(stats.capabilities.len(), 1);
    }

    #[test]
    fn zero_usage_lists_catalog_ids_without_events() {
        let conn = seeded_conn();
        let known = vec![
            "skill:cargo-graph".to_string(),
            "skill:cooking".to_string(),
            "tool:guard".to_string(),
            "skill:never-used".to_string(),
            "tool:also-never".to_string(),
        ];
        let stats = compute_stats(&conn, None, None, &known).unwrap();
        assert_eq!(
            stats.zero_usage,
            vec!["skill:never-used", "tool:also-never"]
        );
    }

    #[test]
    fn fresh_database_is_empty_not_an_error() {
        let conn = Connection::open_in_memory().unwrap();
        let stats = compute_stats(&conn, None, None, &["skill:x".to_string()]).unwrap();
        assert_eq!(stats.event_count, 0);
        assert_eq!(stats.zero_usage, vec!["skill:x"]);
    }

    #[test]
    fn extract_fired_rules_parses_marker_segment() {
        assert_eq!(
            extract_fired_rules(
                "rules brain: top 1 of 3 (best 0.55); rules fired: cargo-graph, guard"
            ),
            vec!["cargo-graph".to_string(), "guard".to_string()]
        );
        assert!(
            extract_fired_rules("2 capabilities matched (top: skill:x, score 0.80)").is_empty()
        );
        assert!(extract_fired_rules("").is_empty());
    }

    #[test]
    fn rationale_preserved_verbatim_through_sink() {
        let conn = seeded_conn();
        let rat: Option<String> = conn
            .query_row(
                "SELECT rationale FROM usage_events WHERE event_type = 'proposed' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(rat.unwrap().starts_with("rules brain:"));
    }
}
