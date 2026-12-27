//! Registers the skim MCP server with coding agents, and removes exactly what it added (src/install/install.ts).

pub mod jsonedit;
pub mod targets;
pub mod toml;

use std::path::Path;

use targets::{ConfigLocation, Scope, TARGETS, location, marker_dirs};

use crate::{fsx, npath};
use skim_core::js::{self, Value};

pub const BACKUP_SUFFIX: &str = ".skim-bak";
/// Instruction files that get a usage line when they already exist; skim never creates them.
const DOC_FILES: &[&str] = &["AGENTS.md", "CLAUDE.md"];
const MARK_START: &str = "<!-- skim -->";
const MARK_END: &str = "<!-- /skim -->";
const DOC_LINE: &str = "Code questions: use the skim MCP server (call skim_explore first) or the skim CLI (skim explore, skim guide).";

/// A file the editors refuse to touch, with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditError(pub String);

pub struct InstallOptions<'a> {
    pub root: &'a str,
    /// Explicit targets; empty: the targets whose project or global directory exists, else claude-code.
    pub targets: &'a [String],
    pub global: bool,
    /// The MCP server command line.
    pub command: &'a [String],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Create,
    Update,
    Remove,
    Delete,
    Unchanged,
    Refused,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Action::Create => "create",
            Action::Update => "update",
            Action::Remove => "remove",
            Action::Delete => "delete",
            Action::Unchanged => "unchanged",
            Action::Refused => "refused",
        }
    }
}

pub struct Change {
    pub file: String,
    pub action: Action,
    /// Targets configured in this file.
    pub targets: Vec<String>,
    /// Why the file is left untouched, with the snippet to insert by hand.
    pub reason: Option<String>,
    /// The full new file content (None when deleted, unchanged or refused).
    pub text: Option<String>,
    /// The skim entry written, for display.
    pub entry: Option<String>,
}

/// The MCP server command of the running skim: this binary, then the absolute root.
pub fn server_command(root: &str) -> Vec<String> {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "skim".into());
    vec![exe, "mcp".into(), "--root".into(), npath::resolve(&[root])]
}

fn detect_targets(root: &str) -> Vec<String> {
    let found: Vec<String> = TARGETS
        .iter()
        .filter(|t| marker_dirs(t, root).iter().any(|d| Path::new(d).exists()))
        .map(|t| t.to_string())
        .collect();
    if found.is_empty() {
        vec!["claude-code".into()]
    } else {
        found
    }
}

/// The file an edit of file writes: file itself or, when it is a symbolic link, what it points to, so the link stays.
/// Fails, before anything is read, when a link on the way points to nothing or, given a project root, leads out of the
/// project, and when what exists there is not a regular file (reading a FIFO would wait for a writer).
fn destination(file: &str, root: Option<&str>) -> Result<String, EditError> {
    let path = Path::new(file);
    if let Some(link) = path.ancestors().find(|p| p.is_symlink() && !p.exists()) {
        return Err(EditError(format!(
            "{} is a symbolic link to a path that does not exist",
            link.display()
        )));
    }
    let real = fsx::real(path);
    let target = match root {
        None => real.to_string_lossy().into_owned(),
        Some(root) => match real.strip_prefix(fsx::real(Path::new(root))) {
            Err(_) => {
                return Err(EditError(format!(
                    "a symbolic link leads outside the project, to {}",
                    real.display()
                )));
            }
            Ok(inside) => npath::join(&[root, &inside.to_string_lossy()]),
        },
    };
    if std::fs::metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err(EditError(format!(
            "{} is not a regular file",
            real.display()
        )));
    }
    Ok(if path.is_symlink() {
        target
    } else {
        file.to_string()
    })
}

fn toml_body(entry: &Value) -> String {
    let o = entry.as_object().expect("an entry is an object");
    let command = o.get("command").and_then(Value::as_str).unwrap_or_default();
    let args: Vec<String> = o
        .get("args")
        .and_then(Value::as_array)
        .unwrap_or(&[])
        .iter()
        .map(|a| js::quote(a.as_str().unwrap_or_default()))
        .collect();
    format!(
        "command = {}\nargs = [{}]\n",
        js::quote(command),
        args.join(", ")
    )
}

fn snippet(loc: &ConfigLocation, entry: &Value) -> String {
    if loc.toml {
        return format!("[{}]\n{}", loc.key[0], toml_body(entry));
    }
    let mut nested = entry.clone();
    for k in loc.key.iter().rev() {
        let mut o = js::Object::new();
        o.insert((*k).to_string(), nested);
        nested = Value::Object(o);
    }
    nested.to_json_pretty()
}

/// The new file text with skim's entry set (install) or removed (uninstall); None when unchanged.
fn edit_config(
    loc: &ConfigLocation,
    text: Option<&str>,
    install: bool,
    command: &[String],
) -> Result<Option<String>, EditError> {
    let entry = loc.entry(command);
    if loc.toml {
        let key = loc.key[0];
        return Ok(match text {
            None => install.then(|| format!("[{key}]\n{}", toml_body(&entry))),
            Some(t) if install => Some(toml::set_table(t, key, &toml_body(&entry))?),
            Some(t) if toml::has_table(t, key) => Some(toml::remove_table(t, key)?),
            Some(t) => Some(t.to_string()),
        });
    }
    let Some(text) = text else {
        return Ok(install.then(|| format!("{}\n", snippet(loc, &entry))));
    };
    if js::trim(text).is_empty() {
        return Ok(Some(if install {
            format!("{}\n", snippet(loc, &entry))
        } else {
            text.to_string()
        }));
    }
    if jsonedit::has_comments(text)? {
        return Err(EditError(
            "the file has comments, which an edit would have to drop".into(),
        ));
    }
    if install {
        let same =
            jsonedit::get_path(text, &loc.key)?.is_some_and(|v| v.to_json() == entry.to_json());
        return Ok(Some(if same {
            text.to_string()
        } else {
            jsonedit::set_path(text, &loc.key, &entry)?
        }));
    }
    Ok(Some(jsonedit::remove_path(text, &loc.key)?))
}

fn empty_config(loc: &ConfigLocation, text: &str) -> bool {
    if loc.toml {
        js::trim(text).is_empty()
    } else {
        jsonedit::is_empty_object(text).unwrap_or(false)
    }
}

fn edit_doc(text: &str, install: bool) -> String {
    let start = text.find(MARK_START);
    let end = start.and_then(|s| text[s..].find(MARK_END).map(|i| s + i));
    let block = format!("{MARK_START}\n{DOC_LINE}\n{MARK_END}\n");
    if let (Some(start), Some(end)) = (start, end) {
        let mut stop = end + MARK_END.len();
        if text.as_bytes().get(stop) == Some(&b'\n') {
            stop += 1;
        }
        if install {
            return format!("{}{block}{}", &text[..start], &text[stop..]);
        }
        // install appended "\n" + block, so take the separating blank line back
        let from = if start > 0 && text[..start].ends_with("\n\n") && stop == text.len() {
            start - 1
        } else {
            start
        };
        return format!("{}{}", &text[..from], &text[stop..]);
    }
    if !install {
        return text.to_string();
    }
    format!(
        "{text}{}{}{block}",
        if text.is_empty() || text.ends_with('\n') {
            ""
        } else {
            "\n"
        },
        if text.is_empty() { "" } else { "\n" }
    )
}

/// The changes install (or uninstall) makes, without writing anything. Files shared by several targets
/// (.mcp.json of claude-code and copilot) are edited once. Instruction files get the usage line only on project
/// installs and only when they exist. A symbolic link is edited at its target; on a project install a path that a link
/// leads out of the project is refused.
pub fn plan_changes(opts: &InstallOptions, install: bool) -> Result<Vec<Change>, String> {
    let scope = if opts.global {
        Scope::Global
    } else {
        Scope::Project
    };
    let targets: Vec<String> = if opts.targets.is_empty() {
        detect_targets(opts.root)
    } else {
        opts.targets.to_vec()
    };
    let root = (scope == Scope::Project).then_some(opts.root);
    let refused = |file: String, targets: Vec<String>, why: &str, text: &str| Change {
        file,
        action: Action::Refused,
        targets,
        reason: Some(format!(
            "{why}; {} this by hand:\n{text}",
            if install { "add" } else { "remove" }
        )),
        text: None,
        entry: None,
    };
    // a path destination() refuses is never read, so uninstall cannot tell whether skim's entry is there
    let unread = |file: String, targets: Vec<String>, why: &str, text: &str| {
        let unknown = if install {
            ""
        } else {
            "; skim did not look into it, so its entry may still be there"
        };
        refused(file, targets, &format!("{why}{unknown}"), text)
    };
    let mut by_file: Vec<(ConfigLocation, Option<EditError>, Vec<String>)> = Vec::new();
    for t in &targets {
        let mut loc = location(t, scope, opts.root);
        let barred = match destination(&loc.file, root) {
            Ok(file) => {
                loc.file = file;
                None
            }
            Err(e) => Some(e),
        };
        match by_file.iter_mut().find(|(l, ..)| l.file == loc.file) {
            Some((.., ts)) => ts.push(t.clone()),
            None => by_file.push((loc, barred, vec![t.clone()])),
        }
    }
    let mut changes = Vec::new();
    for (loc, barred, ts) in by_file {
        let file = loc.file.clone();
        let entry = snippet(&loc, &loc.entry(opts.command));
        if let Some(EditError(m)) = barred {
            changes.push(unread(file, ts, &m, &entry));
            continue;
        }
        let before = if Path::new(&file).exists() {
            Some(std::fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?)
        } else {
            None
        };
        let after = match edit_config(&loc, before.as_deref(), install, opts.command) {
            Ok(a) => a,
            Err(EditError(m)) => {
                changes.push(refused(file, ts, &m, &entry));
                continue;
            }
        };
        if after.is_none() || after == before {
            changes.push(Change {
                file,
                action: Action::Unchanged,
                targets: ts,
                reason: None,
                text: None,
                entry: None,
            });
            continue;
        }
        let after = after.expect("checked");
        // a file skim created (no backup of an earlier version) is deleted when uninstall empties it
        if !install
            && empty_config(&loc, &after)
            && !Path::new(&format!("{file}{BACKUP_SUFFIX}")).exists()
        {
            changes.push(Change {
                file,
                action: Action::Delete,
                targets: ts,
                reason: None,
                text: None,
                entry: None,
            });
            continue;
        }
        let action = if !install {
            Action::Remove
        } else if before.is_none() {
            Action::Create
        } else {
            Action::Update
        };
        changes.push(Change {
            file,
            action,
            targets: ts,
            reason: None,
            text: Some(after),
            entry: install.then_some(entry),
        });
    }
    if scope == Scope::Project {
        for name in DOC_FILES {
            let file = npath::join(&[opts.root, name]);
            if std::fs::symlink_metadata(&file).is_err() {
                continue;
            }
            let file = match destination(&file, root) {
                Ok(target) => target,
                Err(EditError(m)) => {
                    changes.push(unread(file, vec![], &m, DOC_LINE));
                    continue;
                }
            };
            // CLAUDE.md is often a link to AGENTS.md
            if changes.iter().any(|c| c.file == file) {
                continue;
            }
            let before = std::fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?;
            let after = edit_doc(&before, install);
            changes.push(if after == before {
                Change {
                    file,
                    action: Action::Unchanged,
                    targets: vec![],
                    reason: None,
                    text: None,
                    entry: None,
                }
            } else {
                Change {
                    file,
                    action: if install {
                        Action::Update
                    } else {
                        Action::Remove
                    },
                    targets: vec![],
                    reason: None,
                    text: Some(after),
                    entry: install.then(|| DOC_LINE.to_string()),
                }
            });
        }
    }
    Ok(changes)
}

/// Writes the planned changes; an existing file is copied to <file>.skim-bak before skim first edits it.
pub fn apply_changes(changes: &[Change]) -> Result<(), String> {
    for c in changes {
        if matches!(c.action, Action::Unchanged | Action::Refused) {
            continue;
        }
        let backup = format!("{}{BACKUP_SUFFIX}", c.file);
        if Path::new(&c.file).exists() && !Path::new(&backup).exists() && c.action != Action::Delete
        {
            let orig = std::fs::read(&c.file).map_err(|e| format!("{}: {e}", c.file))?;
            fsx::write_atomic(Path::new(&backup), &orig).map_err(|e| format!("{}: {e}", c.file))?;
        }
        if c.action == Action::Delete {
            std::fs::remove_file(&c.file).map_err(|e| format!("{}: {e}", c.file))?;
            continue;
        }
        if let Some(dir) = Path::new(&c.file).parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        fsx::write_atomic(
            Path::new(&c.file),
            c.text.as_deref().unwrap_or_default().as_bytes(),
        )
        .map_err(|e| format!("{}: {e}", c.file))?;
    }
    Ok(())
}

pub fn describe_changes(changes: &[Change], dry_run: bool) -> String {
    let mut lines: Vec<String> = vec![if dry_run {
        "planned changes (dry run, nothing written):".into()
    } else {
        "changes:".into()
    }];
    for c in changes {
        let who = if c.targets.is_empty() {
            String::new()
        } else {
            format!(" [{}]", c.targets.join(", "))
        };
        lines.push(format!("  {:<9} {}{who}", c.action.name(), c.file));
        for text in [&c.entry, &c.reason].into_iter().flatten() {
            lines.extend(text.split('\n').map(|l| format!("      {l}")));
        }
    }
    format!("{}\n", lines.join("\n"))
}
