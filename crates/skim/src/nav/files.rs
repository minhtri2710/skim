//! Workspace file access shared by the read commands (src/nav/files.ts).

use crate::workspace::{Workspace, discovered_files};

/// Larger files are not read as text (generated bundles, data dumps).
const MAX_TEXT_BYTES: u64 = 1_000_000;

/// Every discovered file of every project as sorted logical paths (all file types, not only indexed languages).
pub fn workspace_files(ws: &Workspace) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for p in &ws.projects {
        out.extend(
            discovered_files(ws, p)?
                .into_iter()
                .map(|f| format!("{}{f}", p.prefix)),
        );
    }
    crate::js::sort_strings(&mut out);
    Ok(out)
}

/// UTF-8 text of a workspace file, or None when it is missing, binary (contains NUL) or too large.
pub fn read_text(ws: &Workspace, file: &str) -> Option<String> {
    let abs = ws.abs_path(file).ok()?;
    let meta = std::fs::metadata(&abs).ok()?;
    if !meta.is_file() || meta.len() > MAX_TEXT_BYTES {
        return None;
    }
    let buf = std::fs::read(&abs).ok()?;
    if buf.contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Lines of a text without the empty string after a final newline.
pub fn split_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = crate::re!(r"\r?\n")
        .split(text)
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect();
    if lines.len() > 1 && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// Lines start..end (1-based, inclusive) prefixed with right-aligned line numbers.
pub fn numbered(lines: &[String], start: usize, end: usize) -> Vec<String> {
    let width = end.to_string().len();
    (start..=end)
        .map(|n| {
            format!(
                "{n:>width$}| {}",
                lines.get(n.wrapping_sub(1)).map_or("", String::as_str)
            )
        })
        .collect()
}

/// A scope as a logical path without "./" or a trailing slash; "" (also for ".") is the whole workspace.
pub fn normalize_scope(scope: &str) -> String {
    let s = crate::re!(r"^(\.\/)+").replace_first(scope, "");
    let s = crate::re!(r"\/+$").replace_first(&s, "");
    if s == "." { String::new() } else { s }
}

/// True when the logical path is the scope directory/file itself or lies under it; an empty scope matches everything.
pub fn in_scope(file: &str, scope: &str) -> bool {
    let s = normalize_scope(scope);
    s.is_empty() || file == s || file.starts_with(&format!("{s}/"))
}
