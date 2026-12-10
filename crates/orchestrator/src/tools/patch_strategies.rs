//! Matching strategies for the patch tool.
//!
//! Helper functions used by the patch tool's matching strategies.

use std::path::PathBuf;

// --- Helper functions ---

pub(crate) fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn strip_trailing_ws(s: &str) -> String {
    s.lines()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn count_normalized_matches(
    lines: &[&str],
    norm_old: &str,
    old_line_count: usize,
) -> usize {
    let mut count = 0;
    for start in 0..=lines.len().saturating_sub(old_line_count) {
        let candidate: String = lines[start..start + old_line_count].join("\n");
        if normalize_ws(&candidate) == norm_old {
            count += 1;
        }
    }
    count
}

pub(crate) fn truncate(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        s.to_string()
    } else {
        format!("{}...", &s[..max_len])
    }
}

/// Expand leading ~ to the user's home directory.
pub(crate) fn expand_path(path_str: &str) -> PathBuf {
    if let Some(rest) = path_str.strip_prefix("~/")
        && let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    PathBuf::from(path_str)
}
