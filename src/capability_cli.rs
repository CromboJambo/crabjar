//! Capability picker CLI subcommand handlers.
//!
//! Provides `crabjar capability list|pick|core|activate|deactivate|active` —
//! on-demand activation of skills/tools over the projected catalog
//! (SKILL.md frontmatter + tool registry), scoped per session.
//!
//! Selection is matcher-first with rules-brain escalation (§10.3 decision (b)):
//! weak matches route through `default_strategy`'s composite so silence is a
//! deliberate choice, not a matcher miss. The always-on core (§10.2) persists
//! in the activation DB and is loaded into every picker construction. Rule-set
//! config: `capability_picker/rules.conf` (policy as data; missing = empty).

use crabjar_capability_picker::{
    ActivationStore, Capability, CapabilityKind, EventSource, Picker, SqliteUsageSink, TaskContext,
    collect_all, collect_skill_capabilities, default_strategy, load_rules,
};
use crabjar_lib::{CapabilityCommand, CoreAction};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

type BoxError = Box<dyn std::error::Error>;

/// Tool registry DB relative to project root (shared with `crabjar tool`).
const REGISTRY_DB: &str = "tool_registry/tool_registry.db";
/// Picker activation DB — separate from the catalog DB by design (activation ≠ registration).
const ACTIVATIONS_DB: &str = "capability_picker/activations.db";
/// Default skills directory relative to project root.
const SKILLS_DIR: &str = ".agents/skills";
/// Default TriggerMatcher threshold (mirrors `TriggerMatcher::default`).
const DEFAULT_THRESHOLD: f64 = 0.34;
/// Curated domain-rule config relative to project root (policy as data, spec
/// §10.2/§10.3). Missing file = empty rule set; malformed content errors with
/// line numbers.
const RULES_CONF: &str = "capability_picker/rules.conf";

/// Resolve the skills directory: explicit override, or `<cwd>/.agents/skills`.
fn resolve_skills_dir(override_dir: Option<&str>) -> PathBuf {
    match override_dir {
        Some(dir) => PathBuf::from(dir),
        None => std::env::current_dir()
            .map(|cwd| cwd.join(SKILLS_DIR))
            .unwrap_or_else(|_| PathBuf::from(SKILLS_DIR)),
    }
}

/// Wire a Picker over the registry catalog + skills dir + session activation
/// store, then run `f`. `registry_available` is false when the tool registry
/// DB does not exist yet (skill capabilities still project). `escalate` routes
/// weak matches through the in-process rules brain (spec §10.3).
fn with_picker<T, F>(threshold: f64, skills_dir: &Path, escalate: bool, f: F) -> Result<T, BoxError>
where
    F: FnOnce(&Picker<'_>, bool) -> Result<T, BoxError>,
{
    let root = std::env::current_dir()?;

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

    let caps = match &registry_conn {
        Some(conn) => {
            let registry = crabjar_tool_registry::ToolRegistry::new(conn);
            collect_all(&registry, skills_dir)?
        }
        None => collect_skill_capabilities(skills_dir)?,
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
    // labelled CLI — select/apply/toggle emit through the same Picker path
    // the MCP surface uses.
    let usage_sink = SqliteUsageSink::new(&act_conn)?;
    let picker = Picker::new(caps, store, default_strategy(threshold, escalate, &rules))
        .with_core(core)
        .with_usage(&usage_sink, EventSource::Cli);
    f(&picker, registry_available)
}

/// Serialize one capability with its activation state for the current session.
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

fn handle_list(
    picker: &Picker<'_>,
    registry_available: bool,
    session: &str,
    kind: Option<&str>,
    limit: usize,
) -> Result<Value, BoxError> {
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
        .take(limit)
        .map(|c| capability_json(c, active_ids.contains(&c.id)))
        .collect();

    Ok(json!({
        "success": true,
        "capabilities": {
            "capabilities": caps,
            "count": caps.len(),
            "session": session,
            "kind_filter": kind,
            "registry_available": registry_available,
        }
    }))
}

fn handle_pick(
    picker: &Picker<'_>,
    registry_available: bool,
    session: &str,
    task: &str,
    dry_run: bool,
) -> Result<Value, BoxError> {
    let ctx = TaskContext {
        description: task.to_string(),
        tags: Vec::new(),
        session_id: session.to_string(),
    };
    let sel = picker.select(&ctx)?;
    if !dry_run {
        picker.apply(session, &sel)?;
    }
    let active_after: Vec<String> = picker
        .list_active(session)?
        .into_iter()
        .map(|c| c.id)
        .collect();

    Ok(json!({
        "success": true,
        "selection": serde_json::to_value(&sel)?,
        "applied": !dry_run,
        "session": session,
        "active_after": active_after,
        "core": picker.core_ids(),
        "registry_available": registry_available,
    }))
}

fn handle_toggle(
    picker: &Picker<'_>,
    session: &str,
    id: &str,
    active: bool,
) -> Result<Value, BoxError> {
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
        "session": session,
        "id": id,
        "active": active,
        "active_capabilities": active_ids,
    }))
}

fn handle_active(picker: &Picker<'_>, session: &str) -> Result<Value, BoxError> {
    let active = picker.list_active(session)?;
    let caps: Vec<Value> = active.iter().map(|c| capability_json(c, true)).collect();
    Ok(json!({
        "success": true,
        "session": session,
        "capabilities": { "capabilities": caps, "count": caps.len() }
    }))
}

fn handle_core_list(picker: &Picker<'_>) -> Result<Value, BoxError> {
    let core = picker.core_ids().to_vec();
    Ok(json!({ "success": true, "core": core, "count": core.len() }))
}

fn handle_core_add(picker: &Picker<'_>, id: &str) -> Result<Value, BoxError> {
    let core = picker.add_core(id)?;
    Ok(json!({ "success": true, "added": id, "core": core }))
}

fn handle_core_remove(picker: &Picker<'_>, id: &str) -> Result<Value, BoxError> {
    let core = picker.remove_core(id)?;
    Ok(json!({ "success": true, "removed": id, "core": core }))
}

/// `capability stats` — the flywheel's measurement surface (spec §4): per-
/// capability counts, rule effectiveness, zero-usage trim candidates. Reads
/// captured events through the picker's store; the catalog doubles as the
/// known-id set for the zero-usage report.
fn handle_stats(
    picker: &Picker<'_>,
    since_days: Option<u32>,
    session: Option<&str>,
) -> Result<Value, BoxError> {
    let stats = picker.usage_stats(since_days, session)?;
    Ok(json!({ "success": true, "stats": serde_json::to_value(&stats)? }))
}

/// Dispatch `crabjar capability <subcommand>`.
pub fn handle_capability_command(command: CapabilityCommand) -> Result<Value, BoxError> {
    // Setup params vary by variant; extract before moving `command` into the closure.
    let (threshold, skills_override, escalate) = match &command {
        CapabilityCommand::List { skills_dir, .. } => (DEFAULT_THRESHOLD, skills_dir.clone(), true),
        CapabilityCommand::Pick {
            threshold,
            skills_dir,
            no_escalate,
            ..
        } => (*threshold, skills_dir.clone(), !*no_escalate),
        CapabilityCommand::Activate { .. }
        | CapabilityCommand::Deactivate { .. }
        | CapabilityCommand::Active { .. }
        | CapabilityCommand::Core { .. } => (DEFAULT_THRESHOLD, None, true),
        CapabilityCommand::Stats { skills_dir, .. } => {
            (DEFAULT_THRESHOLD, skills_dir.clone(), true)
        }
    };
    let skills_dir = resolve_skills_dir(skills_override.as_deref());

    with_picker(
        threshold,
        &skills_dir,
        escalate,
        move |picker, registry_available| match command {
            CapabilityCommand::List {
                kind,
                limit,
                session,
                ..
            } => handle_list(picker, registry_available, &session, kind.as_deref(), limit),
            CapabilityCommand::Pick {
                task,
                session,
                dry_run,
                ..
            } => handle_pick(picker, registry_available, &session, &task, dry_run),
            CapabilityCommand::Core { action } => match action {
                CoreAction::List => handle_core_list(picker),
                CoreAction::Add { id } => handle_core_add(picker, &id),
                CoreAction::Remove { id } => handle_core_remove(picker, &id),
            },
            CapabilityCommand::Activate { id, session } => {
                handle_toggle(picker, &session, &id, true)
            }
            CapabilityCommand::Deactivate { id, session } => {
                handle_toggle(picker, &session, &id, false)
            }
            CapabilityCommand::Active { session } => handle_active(picker, &session),
            CapabilityCommand::Stats { since, session, .. } => {
                handle_stats(picker, since, session.as_deref())
            }
        },
    )
}
