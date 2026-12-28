//! Workspace file access shared by the read commands (src/nav/files.ts).

use std::path::Path;

use crate::workspace::{Workspace, discovered_files};

/// Larger files are not read as text (generated bundles, data dumps).
pub const MAX_TEXT_BYTES: u64 = 1_000_000;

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
    skim_core::js::sort_strings(&mut out);
    Ok(out)
}

/// Those of files the index does not hold: what the scan phase and the concealing of stored text read besides it.
pub fn not_indexed(files: &[String], indexed: impl Fn(&str) -> bool) -> Vec<&String> {
    files.iter().filter(|f| !indexed(f)).collect()
}

/// UTF-8 text of a workspace file, or None when it is missing, binary (contains NUL) or too large.
pub fn read_text(ws: &Workspace, file: &str) -> Option<String> {
    let abs = ws.abs_path(file).ok()?;
    text_at(Path::new(&abs)).ok()?
}

/// The same, telling a file that cannot be read from one that is no text.
pub fn text_at(path: &Path) -> std::io::Result<Option<String>> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() || meta.len() > MAX_TEXT_BYTES {
        return Ok(None);
    }
    let buf = std::fs::read(path)?;
    if buf.contains(&0) {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

/// Lines of a text without the empty string after a final newline.
/// The lines of a file as its index facts count them (crate::cite::lines_of), without a last empty one.
pub fn split_lines(file: &str, text: &str) -> Vec<String> {
    let mut lines = crate::cite::lines_of(file, text);
    if lines.len() > 1 && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// A scope as a logical path without "./" or a trailing slash; "" (also for ".") is the whole workspace.
pub fn normalize_scope(scope: &str) -> String {
    let s = skim_core::re!(r"^(\.\/)+").replace_first(scope, "");
    let s = skim_core::re!(r"\/+$").replace_first(&s, "");
    if s == "." { String::new() } else { s }
}

/// True when the logical path is the scope directory/file itself or lies under it; an empty scope matches everything.
pub fn in_scope(file: &str, scope: &str) -> bool {
    let s = normalize_scope(scope);
    s.is_empty() || file == s || file.starts_with(&format!("{s}/"))
}
