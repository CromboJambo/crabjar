//! Capability picker MCP tools — on-demand skill/tool activation over MCP.
//!
//! Catalog + activation paths mirror the `crabjar capability` CLI (cwd-relative),
//! so CLI and MCP share one activation state (`capability_picker/activations.db`).
//! Unlike the registry tools in this crate (server-local ephemeral DB), capability
//! tools operate on the real project ecosystem: `.agents/skills/*/SKILL.md` plus
//! `tool_registry/tool_registry.db` when present.
//!
//! Selection is matcher-first with rules-brain escalation (§10.3 decision (b)):
//! `search`/`select` route weak matches through `default_strategy`'s composite,
//! so silence is a deliberate choice, not a matcher miss. Opt out per call with
//! `escalate: false`. The always-on core (§10.2) persists in the activation DB
//! and is loaded into every picker construction.

use crabjar_capability_picker::{
    ActivationStore, Capability, CapabilityKind, EventSource, Picker, SqliteUsageSink, TaskContext,
    collect_all, collect_skill_capabilities, default_strategy, load_rules,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

// Request payloads live in their own module (500-LoC gate); re-exported here
// so `capability_tools::Capability*Request` paths keep working.
pub use crate::capability_requests::*;

/// Tool registry DB relative to project root (shared with `crabjar tool` CLI).
pub const REGISTRY_DB: &str = "tool_registry/tool_registry.db";
/// Picker activation DB — separate from the catalog DB by design.
pub const ACTIVATIONS_DB: &str = "capability_picker/activations.db";
/// Default skills directory relative to project root.
pub const SKILLS_DIR: &str = ".agents/skills";
/// Default session id when none is given.
pub const DEFAULT_SESSION: &str = "default";
/// Default TriggerMatcher threshold (mirrors `TriggerMatcher::default`).
pub const DEFAULT_THRESHOLD: f64 = 0.34;
/// Default catalog listing limit.
pub const DEFAULT_LIMIT: usize = 200;
/// Curated domain-rule config relative to project root (policy as data, spec
/// §10.2/§10.3). Missing file = empty rule set; malformed content errors with
/// line numbers.
pub const RULES_CONF: &str = "capability_picker/rules.conf";

type BoxError = Box<dyn std::error::Error>;

// --- Internal wiring (root-parameterized for testability) ---

/// Resolve the skills dir: explicit override, or `<root>/.agents/skills`.
fn resolve_skills_dir(root: &Path, override_dir: Option<&str>) -> PathBuf {
    match override_dir {
        Some(dir) => PathBuf::from(dir),
        None => root.join(SKILLS_DIR),
    }
}

/// Wire a Picker over `root`'s catalog + activations DB and run `f`.
/// The bool reports registry availability (false when the tool registry DB
/// does not exist yet — skill capabilities still project). `escalate` routes
/// weak matches through the in-process rules brain (spec §10.3).
fn with_picker<T, F>(
    root: &Path,
    threshold: f64,
    skills_dir: Option<&str>,
    escalate: bool,
    f: F,
) -> Result<T, BoxError>
where
    F: FnOnce(&Picker<'_>, bool) -> Result<T, BoxError>,
{
    let registry_path = root.join(REGISTRY_DB);
    let registry_conn = if registry_path.exists() {
        let conn = rusqlite::Connection::open(&registry_path)?;
        // Initialize schema if needed (mirrors commands::tool::list).
        conn.execute_batch(crabjar_tool_registry::schema::TOOL_REGISTRY_SCHEMA)?;
        Some(conn)
    } else {
        None
    };
    let registry_available = registry_conn.is_some();

    let dir = resolve_skills_dir(root, skills_dir);
    let caps = match &registry_conn {
        Some(conn) => {
            let registry = crabjar_tool_registry::ToolRegistry::new(conn);
            collect_all(&registry, &dir)?
        }
        None => collect_skill_capabilities(&dir)?,
    };

    let act_path = root.join(ACTIVATIONS_DB);
    if let Some(parent) = act_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let act_conn = rusqlite::Connection::open(&act_path)?;
    let store = ActivationStore::new(&act_conn);
    store.init()?;
    let core = store.list_core()?;
    let rules = load_rules(&root.join(RULES_CONF))?;

    // Flywheel capture (spec §2): one sink over the shared activation DB,
    // labelled MCP — select/apply/toggle emit through the same Picker path.
    let usage_sink = SqliteUsageSink::new(&act_conn)?;
    let picker = Picker::new(caps, store, default_strategy(threshold, escalate, &rules))
        .with_core(core)
        .with_usage(&usage_sink, EventSource::Mcp);
    f(&picker, registry_available)
}

/// Serialize one capability with its activation state for the session.
fn capability_json(c: &Capability, active: bool) -> Value {
    json!({
        "id": c.id,
        "name": c.name,
        "kind": if matches!(c.kind, CapabilityKind::Skill) { "skill" } else { "tool" },
        "description": c.description,
        "triggers": c.triggers,
        "tags": c.tags,
        "origin": c.origin,
        "execution_policy": c.execution_policy,
        "trust_layer": c.trust_layer,
        "active": active,
    })
}

fn search_at(
    root: &Path,
    task: &str,
    session: Option<&str>,
    threshold: Option<f64>,
    skills_dir: Option<&str>,
    escalate: Option<bool>,
) -> Result<Value, BoxError> {
    let session = session.unwrap_or(DEFAULT_SESSION);
    with_picker(
        root,
        threshold.unwrap_or(DEFAULT_THRESHOLD),
        skills_dir,
        escalate.unwrap_or(true),
        |picker, registry_available| {
            let ctx = TaskContext {
                description: task.to_string(),
                tags: Vec::new(),
                session_id: session.to_string(),
            };
            let sel = picker.select(&ctx)?;
            Ok(json!({
                "success": true,
                "proposal_only": true,
                "selection": serde_json::to_value(&sel)?,
                "session": session,
                "registry_available": registry_available,
            }))
        },
    )
}

fn select_at(
    root: &Path,
    task: &str,
    session: Option<&str>,
    threshold: Option<f64>,
    skills_dir: Option<&str>,
    escalate: Option<bool>,
) -> Result<Value, BoxError> {
    let session = session.unwrap_or(DEFAULT_SESSION);
    with_picker(
        root,
        threshold.unwrap_or(DEFAULT_THRESHOLD),
        skills_dir,
        escalate.unwrap_or(true),
        |picker, registry_available| {
            let ctx = TaskContext {
                description: task.to_string(),
                tags: Vec::new(),
                session_id: session.to_string(),
            };
            let sel = picker.select(&ctx)?;
            picker.apply(session, &sel)?;
            let active_after: Vec<String> = picker
                .list_active(session)?
                .into_iter()
                .map(|c| c.id)
                .collect();
            Ok(json!({
                "success": true,
                "applied": true,
                "selection": serde_json::to_value(&sel)?,
                "session": session,
                "active_after": active_after,
                "registry_available": registry_available,
            }))
        },
    )
}

fn toggle_at(
    root: &Path,
    id: &str,
    session: Option<&str>,
    active: bool,
) -> Result<Value, BoxError> {
    let session = session.unwrap_or(DEFAULT_SESSION);
    with_picker(root, DEFAULT_THRESHOLD, None, true, |picker, _| {
        if active {
            picker.activate(session, id)?;
        } else {
            picker.deactivate(session, id)?;
        }
        let active_ids: Vec<String> = picker
            .list_active(session)?
            .into_iter()
            .map(|c| c.id)
            .collect();
        Ok(json!({
            "success": true,
            "id": id,
            "active": active,
            "session": session,
            "active_capabilities": active_ids,
        }))
    })
}

fn list_active_at(root: &Path, session: Option<&str>) -> Result<Value, BoxError> {
    let session = session.unwrap_or(DEFAULT_SESSION);
    with_picker(root, DEFAULT_THRESHOLD, None, true, |picker, _| {
        let caps = picker.list_active(session)?;
        let values: Vec<Value> = caps.iter().map(|c| capability_json(c, true)).collect();
        Ok(json!({
            "success": true,
            "session": session,
            "count": values.len(),
            "capabilities": values,
        }))
    })
}

fn list_at(
    root: &Path,
    kind: Option<&str>,
    limit: Option<usize>,
    session: Option<&str>,
    skills_dir: Option<&str>,
) -> Result<Value, BoxError> {
    let session = session.unwrap_or(DEFAULT_SESSION);
    with_picker(
        root,
        DEFAULT_THRESHOLD,
        skills_dir,
        true,
        |picker, registry_available| {
            let active_ids: Vec<String> = picker
                .list_active(session)?
                .into_iter()
                .map(|c| c.id)
                .collect();
            let caps: Vec<Value> = picker
                .catalog()
                .iter()
                .filter(|c| match kind {
                    Some("skill") => matches!(c.kind, CapabilityKind::Skill),
                    Some("tool") => matches!(c.kind, CapabilityKind::Tool),
                    _ => true,
                })
                .take(limit.unwrap_or(DEFAULT_LIMIT))
                .map(|c| capability_json(c, active_ids.contains(&c.id)))
                .collect();
            Ok(json!({
                "success": true,
                "session": session,
                "count": caps.len(),
                "capabilities": caps,
                "registry_available": registry_available,
            }))
        },
    )
}

// --- Public wrappers (cwd-relative; String returns per rmcp tool convention) ---

fn error_value(msg: &str) -> Value {
    json!({ "success": false, "error": msg })
}

fn error_string(msg: &str) -> String {
    serde_json::to_string_pretty(&error_value(msg)).unwrap_or_else(|_| format!("Error: {msg}"))
}

fn respond<F>(f: F) -> String
where
    F: FnOnce(&Path) -> Result<Value, BoxError>,
{
    match std::env::current_dir() {
        Ok(root) => match f(&root) {
            Ok(v) => serde_json::to_string_pretty(&v)
                .unwrap_or_else(|e| format!("Error serializing: {e}")),
            Err(e) => error_string(&e.to_string()),
        },
        Err(e) => error_string(&e.to_string()),
    }
}

/// Propose which capabilities should be active for a task (commits nothing).
#[allow(clippy::too_many_arguments)]
pub fn search(
    task: &str,
    session: Option<&str>,
    threshold: Option<f64>,
    skills_dir: Option<&str>,
    escalate: Option<bool>,
) -> String {
    respond(move |root| search_at(root, task, session, threshold, skills_dir, escalate))
}

/// Select capabilities for a task and activate them for the session.
#[allow(clippy::too_many_arguments)]
pub fn select(
    task: &str,
    session: Option<&str>,
    threshold: Option<f64>,
    skills_dir: Option<&str>,
    escalate: Option<bool>,
) -> String {
    respond(move |root| select_at(root, task, session, threshold, skills_dir, escalate))
}

/// Activate or deactivate a capability for a session.
pub fn toggle(id: &str, session: Option<&str>, active: bool) -> String {
    respond(move |root| toggle_at(root, id, session, active))
}

/// List capabilities active in a session.
pub fn list_active(session: Option<&str>) -> String {
    respond(move |root| list_active_at(root, session))
}

/// Browse the capability catalog with per-session activation state.
pub fn list(
    kind: Option<&str>,
    limit: Option<usize>,
    session: Option<&str>,
    skills_dir: Option<&str>,
) -> String {
    respond(move |root| list_at(root, kind, limit, session, skills_dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    /// Fixture project root: two skills (demo-skill matches cargo tasks, cooking does not).
    fn fixture() -> tempfile::TempDir {
        let dir = tempdir().unwrap();
        for (name, desc) in [
            ("demo-skill", "Use for cargo dependency graph analysis."),
            ("cooking", "Recipes and kitchen techniques."),
        ] {
            let skill = dir.path().join(".agents/skills").join(name);
            fs::create_dir_all(&skill).unwrap();
            fs::write(
                skill.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: |\n  {desc}\n---\n"),
            )
            .unwrap();
        }
        dir
    }

    #[test]
    fn search_proposes_without_committing() {
        let dir = fixture();
        let v = search_at(
            dir.path(),
            "cargo dependency graph analysis",
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(v["success"], json!(true));
        assert_eq!(v["proposal_only"], json!(true));
        let activate = v["selection"]["activate"].as_array().unwrap();
        assert!(activate.iter().any(|id| id == "skill:demo-skill"));
        // Proposal committed nothing.
        let active = list_active_at(dir.path(), Some("default")).unwrap();
        assert_eq!(active["count"], json!(0));
    }

    #[test]
    fn select_commits_activations_per_session() {
        let dir = fixture();
        let v = select_at(
            dir.path(),
            "cargo dependency graph analysis",
            Some("s1"),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(v["applied"], json!(true));
        let active = list_active_at(dir.path(), Some("s1")).unwrap();
        assert_eq!(active["count"], json!(1));
        // Other sessions unaffected.
        let other = list_active_at(dir.path(), Some("s2")).unwrap();
        assert_eq!(other["count"], json!(0));
    }

    #[test]
    fn weak_match_escalates_through_rules_brain() {
        let dir = fixture();
        // The matcher comes up empty on this task; with escalation (default)
        // the composite marks the rationale, and opt-out keeps the bare result.
        let on = search_at(
            dir.path(),
            "tune the quantum flux capacitor",
            None,
            None,
            None,
            Some(true),
        )
        .unwrap();
        let rationale = on["selection"]["rationale"].as_str().unwrap();
        assert!(rationale.starts_with("escalated ("), "got: {rationale}");

        let off = search_at(
            dir.path(),
            "tune the quantum flux capacitor",
            None,
            None,
            None,
            Some(false),
        )
        .unwrap();
        let rationale = off["selection"]["rationale"].as_str().unwrap();
        assert!(!rationale.starts_with("escalated ("), "got: {rationale}");
    }

    #[test]
    fn toggle_round_trip() {
        let dir = fixture();
        let on = toggle_at(dir.path(), "skill:cooking", Some("s1"), true).unwrap();
        assert_eq!(on["active"], json!(true));
        let off = toggle_at(dir.path(), "skill:cooking", Some("s1"), false).unwrap();
        assert_eq!(off["active_capabilities"], json!([]));
    }

    #[test]
    fn toggle_unknown_id_errors() {
        let dir = fixture();
        assert!(toggle_at(dir.path(), "skill:nope", None, true).is_err());
    }

    #[test]
    fn list_filters_by_kind_and_marks_active() {
        let dir = fixture();
        toggle_at(dir.path(), "skill:cooking", Some("default"), true).unwrap();
        let v = list_at(dir.path(), Some("skill"), None, Some("default"), None).unwrap();
        assert_eq!(v["count"], json!(2));
        let caps = v["capabilities"].as_array().unwrap();
        let cooking = caps.iter().find(|c| c["id"] == "skill:cooking").unwrap();
        assert_eq!(cooking["active"], json!(true));
    }

    #[test]
    fn missing_skills_dir_is_graceful() {
        let dir = tempdir().unwrap(); // no .agents/skills at all
        let v = list_at(dir.path(), None, None, Some("default"), None).unwrap();
        assert_eq!(v["count"], json!(0));
    }
}
