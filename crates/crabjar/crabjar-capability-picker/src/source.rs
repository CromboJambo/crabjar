//! Capability sources — project skills and tools into the unified [`Capability`] model.
//!
//! Skills are read from `.agents/skills/**/SKILL.md` frontmatter (the real ecosystem;
//! `crabjar-skills`' manifest.json loader sees none of these — see AGENTS.md). The scan
//! is recursive: a directory with SKILL.md is a skill; one without is treated as a
//! category and descended into (Hermes layout nests skills as `<category>/<skill>/`).
//! Hidden directories (`.archive`, `.git`) are never scanned. Tools come from the tool
//! registry catalog. This crate never mutates either source.

use crate::capability::{Capability, CapabilityKind};
use crate::error::Result;
use std::collections::HashSet;
use std::path::Path;

/// Maximum category-nesting depth for the recursive skill scan (Hermes uses up to two:
/// `mlops/evaluation/<skill>`). Bounds the walk against pathological trees.
const MAX_SCAN_DEPTH: usize = 3;

/// Parsed SKILL.md frontmatter fields relevant to selection.
#[derive(Debug, Default, Clone)]
struct Frontmatter {
    name: String,
    description: String,
    triggers: Vec<String>,
}

/// Extract and parse the YAML frontmatter block between `---` delimiters.
///
/// Dependency-free focused parser (no serde_yaml): handles `key: value`, block
/// scalars (`description: |` / `|-` / `>`), and top-level `- item` lists under
/// `triggers:`. Nested `metadata.hermes.tags` is intentionally not parsed (rare;
/// future work). Returns `None` when no frontmatter block is present.
fn parse_frontmatter(content: &str) -> Option<Frontmatter> {
    let mut lines = content.lines().peekable();
    if !matches!(lines.peek(), Some(l) if l.trim() == "---") {
        return None;
    }
    lines.next();

    let mut fm = Frontmatter::default();
    let mut in_block = false;
    let mut block_buf: Vec<String> = Vec::new();

    while let Some(line) = lines.next() {
        let is_delim = line.trim() == "---";

        if in_block {
            if line.starts_with(' ') || line.starts_with('\t') {
                block_buf.push(line.trim().to_string());
                continue;
            }
            // Block scalar ended: flush, then handle the terminating line.
            fm.description = block_buf.join(" ");
            in_block = false;
            if is_delim {
                break;
            }
        }

        if is_delim {
            break;
        }

        let trimmed = line.trim_end();
        if let Some(v) = trimmed.strip_prefix("name:") {
            fm.name = clean_scalar(v);
        } else if let Some(v) = trimmed.strip_prefix("description:") {
            let v = v.trim();
            if v == "|" || v == "|-" || v == ">" || v == ">-" {
                in_block = true;
                block_buf.clear();
            } else {
                fm.description = clean_scalar(v);
            }
        } else if trimmed.starts_with("triggers:") {
            while let Some(next) = lines.peek() {
                if let Some(item) = next.trim().strip_prefix("- ") {
                    fm.triggers.push(clean_scalar(item));
                    lines.next();
                } else {
                    break;
                }
            }
        }
    }

    if in_block && !block_buf.is_empty() {
        fm.description = block_buf.join(" ");
    }
    Some(fm)
}

/// Trim whitespace and surrounding quotes from a YAML scalar value.
fn clean_scalar(s: &str) -> String {
    s.trim().trim_matches('"').trim_matches('\'').to_string()
}

/// Build a skill capability from a directory containing SKILL.md, or `None`
/// when the file is unreadable or lacks a frontmatter block.
fn skill_capability(skill_dir: &Path) -> Option<Capability> {
    let content = std::fs::read_to_string(skill_dir.join("SKILL.md")).ok()?;
    let fm = parse_frontmatter(&content)?;
    let name = if fm.name.is_empty() {
        skill_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string()
    } else {
        fm.name
    };
    Some(Capability {
        id: format!("skill:{name}"),
        name,
        kind: CapabilityKind::Skill,
        description: fm.description,
        triggers: fm.triggers,
        tags: Vec::new(),
        origin: "skills-dir".to_string(),
        execution_policy: "low_risk".to_string(),
        trust_layer: 3,
    })
}

/// Recursive scan: project skills, descend into category directories.
/// Entries are visited in sorted-path order for deterministic catalogs;
/// hidden directories (`.archive`, `.git`, …) are skipped at every level.
fn collect_into(dir: &Path, caps: &mut Vec<Capability>, depth: usize) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<std::path::PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let hidden = path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.starts_with('.'));
        if hidden || !path.is_dir() {
            continue;
        }
        // A directory with SKILL.md is a skill; read failure or missing
        // frontmatter yields None. Descend regardless: category directories
        // may carry an overview file while still containing nested skills.
        // The depth limit bounds the walk; id dedup handles collisions.
        if let Some(cap) = skill_capability(&path) {
            caps.push(cap);
        }
        collect_into(&path, caps, depth + 1);
    }
}

/// Project skill capabilities from `.agents/skills/**/SKILL.md` frontmatter.
///
/// Graceful: a missing directory yields an empty vec (not an error). Duplicate
/// ids (same frontmatter `name` in two directories) collapse to the first
/// hit in sorted-path order.
pub fn collect_skill_capabilities(skills_dir: &Path) -> Result<Vec<Capability>> {
    let mut caps = Vec::new();
    if !skills_dir.is_dir() {
        return Ok(caps);
    }
    collect_into(skills_dir, &mut caps, 0);
    let mut seen: HashSet<String> = HashSet::new();
    caps.retain(|c| seen.insert(c.id.clone()));
    Ok(caps)
}

/// Project tool capabilities from the tool registry catalog.
pub fn collect_tool_capabilities(
    registry: &crabjar_tool_registry::ToolRegistry<'_>,
) -> Result<Vec<Capability>> {
    let rows = registry.list_all(1000)?;
    Ok(rows
        .into_iter()
        .map(|r| Capability {
            id: format!("tool:{}", r.name),
            name: r.name,
            kind: CapabilityKind::Tool,
            description: r.description,
            triggers: Vec::new(),
            tags: Vec::new(),
            origin: "tool-registry".to_string(),
            execution_policy: r.execution_policy,
            trust_layer: r.trust_layer,
        })
        .collect())
}

/// Collect all capabilities from both sources, deduped by id (skills win over tools).
pub fn collect_all(
    registry: &crabjar_tool_registry::ToolRegistry<'_>,
    skills_dir: &Path,
) -> Result<Vec<Capability>> {
    let mut caps = collect_skill_capabilities(skills_dir)?;
    let mut seen: HashSet<String> = caps.iter().map(|c| c.id.clone()).collect();
    for tool in collect_tool_capabilities(registry)? {
        if seen.insert(tool.id.clone()) {
            caps.push(tool);
        }
    }
    Ok(caps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn parse_frontmatter_block_scalar_description() {
        let content = "---\nname: cargo-graph\ndescription: |\n  Use this skill when you\n  need the dependency graph.\n---\n\n# Body\n";
        let fm = parse_frontmatter(content).unwrap();
        assert_eq!(fm.name, "cargo-graph");
        assert_eq!(
            fm.description,
            "Use this skill when you need the dependency graph."
        );
        assert!(fm.triggers.is_empty());
    }

    #[test]
    fn parse_frontmatter_inline_and_triggers() {
        let content =
            "---\nname: x\ndescription: \"does things\"\ntriggers:\n  - alpha\n  - beta\n---\n";
        let fm = parse_frontmatter(content).unwrap();
        assert_eq!(fm.name, "x");
        assert_eq!(fm.description, "does things");
        assert_eq!(fm.triggers, vec!["alpha".to_string(), "beta".to_string()]);
    }

    #[test]
    fn parse_frontmatter_absent_returns_none() {
        assert!(parse_frontmatter("# no frontmatter\n").is_none());
    }

    #[test]
    fn collect_skills_from_tempdir() {
        let dir = tempdir().unwrap();
        let skill_dir = dir.path().join("demo-skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: |\n  Use for demo tasks.\n---\n",
        )
        .unwrap();

        let caps = collect_skill_capabilities(dir.path()).unwrap();
        assert_eq!(caps.len(), 1);
        assert_eq!(caps[0].id, "skill:demo-skill");
        assert_eq!(caps[0].kind, CapabilityKind::Skill);
        assert!(caps[0].description.contains("demo tasks"));
    }

    #[test]
    fn collect_skills_missing_dir_is_empty() {
        let caps = collect_skill_capabilities(Path::new("/nonexistent/skills/dir")).unwrap();
        assert!(caps.is_empty());
    }

    fn write_skill(dir: &Path, name: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: | \n  Use for {name} tasks.\n---\n"),
        )
        .unwrap();
    }

    #[test]
    fn nested_category_skills_are_projected() {
        // Hermes layout: skills/<category>/<skill>/SKILL.md
        let dir = tempdir().unwrap();
        write_skill(
            &dir.path().join("crabjar").join("cargo-graph"),
            "cargo-graph",
        );
        write_skill(
            &dir.path().join("devops").join("fleet-rolecall"),
            "fleet-rolecall",
        );

        let caps = collect_skill_capabilities(dir.path()).unwrap();
        let ids: Vec<&str> = caps.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["skill:cargo-graph", "skill:fleet-rolecall"]);
    }

    #[test]
    fn two_level_nesting_is_projected() {
        // Hermes has mlops/evaluation/<skill> — two category levels.
        let dir = tempdir().unwrap();
        write_skill(
            &dir.path().join("mlops").join("evaluation").join("lm-eval"),
            "lm-eval",
        );

        let caps = collect_skill_capabilities(dir.path()).unwrap();
        assert_eq!(caps.len(), 1);
        assert_eq!(caps[0].id, "skill:lm-eval");
    }

    #[test]
    fn hidden_dirs_are_never_scanned() {
        let dir = tempdir().unwrap();
        write_skill(
            &dir.path().join(".archive").join("dead-skill"),
            "dead-skill",
        );
        write_skill(&dir.path().join(".git").join("hooks-skill"), "hooks-skill");
        write_skill(&dir.path().join("live-skill"), "live-skill");

        let caps = collect_skill_capabilities(dir.path()).unwrap();
        assert_eq!(caps.len(), 1);
        assert_eq!(caps[0].id, "skill:live-skill");
    }

    #[test]
    fn duplicate_names_collapse_to_first_sorted_hit() {
        let dir = tempdir().unwrap();
        // Same frontmatter name in two directories → one capability.
        write_skill(&dir.path().join("zz-copy"), "dup-name");
        write_skill(&dir.path().join("aa-original"), "dup-name");

        let caps = collect_skill_capabilities(dir.path()).unwrap();
        assert_eq!(caps.len(), 1);
    }

    #[test]
    fn category_dir_with_own_skill_md_projects_and_descends() {
        // A category that also carries an overview SKILL.md: both the
        // category and its nested skills must surface (over-visibility beats
        // silent skips when governing trims).
        let dir = tempdir().unwrap();
        write_skill(&dir.path().join("devops"), "devops");
        write_skill(&dir.path().join("devops").join("toolkit"), "toolkit");

        let caps = collect_skill_capabilities(dir.path()).unwrap();
        let ids: Vec<&str> = caps.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["skill:devops", "skill:toolkit"]);
    }
}
