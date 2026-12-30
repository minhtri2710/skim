//! compile_commands.json: the include directories and macro definitions a C/C++ translation unit is built with, read
//! from the file's text. Commands are split into words by quoting rules and never run or passed to a shell.

use std::collections::HashMap;

use crate::npath;
use crate::reads::Reads;
use skim_core::js;
use skim_core::js::Value;

/// What one translation unit is compiled with, in logical (project-relative) terms.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Unit {
    /// -iquote directories, searched for "x.h" only.
    pub quote: Vec<String>,
    /// -I, -isystem and -idirafter directories in command-line order.
    pub include: Vec<String>,
    /// -D macros: name and value ("1" when none is given). A later -U removes the macro.
    pub defines: Vec<(String, String)>,
    pub undefs: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct CompileDb {
    pub units: HashMap<String, Unit>,
    /// Entries and flags that were not understood, sorted; reported as index caveats.
    pub caveats: Vec<String>,
}

/// Words of a command line by POSIX quoting (single and double quotes, backslash); no expansion of any kind.
pub fn split_command(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, c) if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') if matches!(chars.peek(), Some('"' | '\\' | '$' | '`')) => {
                cur.push(chars.next().unwrap());
            }
            (None, '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                    started = true;
                }
            }
            (_, c) => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(cur);
    }
    words
}

/// Where a project's compile database is looked for, relative to its root; the first that exists is used.
pub const FILES: &[&str] = &["compile_commands.json", "build/compile_commands.json"];

/// The compile database of a project directory, empty when it has none. An unreadable file is a caveat.
pub fn load(root: &str, prefix: &str) -> CompileDb {
    load_noting(root, prefix, None)
}

/// load, noting in reads what it reads and does not find.
pub fn load_noting(root: &str, prefix: &str, reads: Option<&Reads>) -> CompileDb {
    let Some(rel) = FILES.iter().find(|f| {
        let abs = npath::join(&[root, f]);
        let found = std::path::Path::new(&abs).is_file();
        if let Some(r) = reads.filter(|_| !found) {
            r.missing(&abs);
        }
        found
    }) else {
        return CompileDb::default();
    };
    let abs = npath::join(&[root, rel]);
    let name = format!("{prefix}{rel}");
    let text = crate::fsx::read_utf8(std::path::Path::new(&abs));
    if let Some(r) = reads {
        match &text {
            Ok(t) => r.text(&abs, t),
            Err(_) => r.missing(&abs),
        }
    }
    match text {
        Ok(text) => CompileDb::parse(&text, &name, root, prefix),
        Err(e) => CompileDb {
            units: HashMap::new(),
            caveats: vec![format!(
                "{name} could not be read ({e}): no compile flags used"
            )],
        },
    }
}

impl CompileDb {
    /// Reads one compile_commands.json. root is the absolute project directory, prefix its logical prefix; file names
    /// the database in caveats. A malformed file or entry is a caveat, never an error: the rest is still used.
    pub fn parse(text: &str, file: &str, root: &str, prefix: &str) -> CompileDb {
        let mut db = CompileDb::default();
        let mut caveats: Vec<String> = Vec::new();
        let value = match js::parse_json(text) {
            Ok(v) => v,
            Err(e) => {
                db.caveats = vec![format!(
                    "{file} is not valid JSON ({e}): no compile flags used"
                )];
                return db;
            }
        };
        let Some(entries) = value.as_array() else {
            db.caveats = vec![format!(
                "{file} is not a list of compile commands: no compile flags used"
            )];
            return db;
        };
        let logical = |abs: &str| -> Option<String> {
            let rel = npath::relative(root, abs);
            (!(rel == ".." || rel.starts_with("../") || npath::is_absolute(&rel)))
                .then(|| format!("{prefix}{rel}"))
        };
        let mut skipped = 0;
        let mut outside = 0;
        let mut response = 0;
        let mut merged: HashMap<String, Vec<Unit>> = HashMap::new();
        for (i, e) in entries.iter().enumerate() {
            let Some(o) = e.as_object() else {
                skipped += 1;
                continue;
            };
            let get = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
            let (Some(dir), Some(source)) = (get("directory"), get("file")) else {
                caveats.push(format!("{file} entry {i} lacks directory or file"));
                continue;
            };
            let words: Vec<String> =
                match (o.get("arguments").and_then(Value::as_array), get("command")) {
                    (Some(a), _) => a
                        .iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect(),
                    (None, Some(c)) => split_command(&c),
                    _ => {
                        caveats.push(format!(
                            "{file} entry {i} has neither command nor arguments"
                        ));
                        continue;
                    }
                };
            let abs = |p: &str| {
                if npath::is_absolute(p) {
                    npath::normalize(p)
                } else {
                    npath::join(&[&dir, p])
                }
            };
            let Some(source) = logical(&abs(&source)) else {
                outside += 1;
                continue;
            };
            let mut unit = Unit::default();
            let mut it = words.iter().skip(1);
            while let Some(w) = it.next() {
                let mut take = |flag: &str| -> Option<String> {
                    w.strip_prefix(flag).map(|rest| {
                        if rest.is_empty() {
                            it.next().cloned().unwrap_or_default()
                        } else {
                            rest.to_string()
                        }
                    })
                };
                if w.starts_with('@') {
                    response += 1;
                } else if let Some(d) = take("-iquote") {
                    unit.quote.extend(logical(&abs(&d)));
                } else if let Some(d) = take("-isystem").or_else(|| take("-idirafter")) {
                    unit.include.extend(logical(&abs(&d)));
                } else if let Some(d) = take("-I") {
                    unit.include.extend(logical(&abs(&d)));
                } else if let Some(d) = take("-D") {
                    let (name, value) = d.split_once('=').unwrap_or((&d, "1"));
                    unit.undefs.retain(|u| u != name);
                    unit.defines.retain(|(n, _)| n != name);
                    unit.defines.push((name.to_string(), value.to_string()));
                } else if let Some(n) = take("-U") {
                    unit.defines.retain(|(d, _)| *d != n);
                    unit.undefs.push(n);
                }
            }
            merged.entry(source).or_default().push(unit);
        }
        for (source, mut units) in merged {
            if units.iter().any(|u| *u != units[0]) {
                caveats.push(format!(
                    "{source} is built with different flags by {} entries of {file}: no compile flags used for it",
                    units.len()
                ));
                continue;
            }
            db.units.insert(source, units.swap_remove(0));
        }
        if skipped > 0 {
            caveats.push(format!("{file} has {skipped} entries that are not objects"));
        }
        if outside > 0 {
            caveats.push(format!(
                "{file} has {outside} entries for files outside the project: ignored"
            ));
        }
        if response > 0 {
            caveats.push(format!(
                "{file} uses {response} response files (@file) that are not read: their flags are unknown"
            ));
        }
        js::sort_strings(&mut caveats);
        db.caveats = caveats;
        db
    }

    /// The flags a file is compiled with. A file without an entry (a header) gets what every entry agrees on, so that
    /// a directory only some units search is not assumed for it.
    pub fn flags_for(&self, file: &str) -> Unit {
        if let Some(u) = self.units.get(file) {
            return u.clone();
        }
        let mut all = self.units.iter().collect::<Vec<_>>();
        all.sort_by(|a, b| a.0.cmp(b.0));
        let Some((_, first)) = all.first() else {
            return Unit::default();
        };
        let mut common = (*first).clone();
        for (_, u) in &all[1..] {
            common.quote.retain(|d| u.quote.contains(d));
            common.include.retain(|d| u.include.contains(d));
            common.defines.retain(|d| u.defines.contains(d));
            common.undefs.retain(|d| u.undefs.contains(d));
        }
        common
    }
}

/// The operands of t around a top-level operator (outside parentheses); None when it has none.
fn split_top<'a>(t: &'a str, op: &str) -> Option<Vec<&'a str>> {
    let mut depth = 0usize;
    let mut parts = Vec::new();
    let mut from = 0;
    let bytes = t.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ if depth == 0 && t[i..].starts_with(op) => {
                parts.push(&t[from..i]);
                i += op.len();
                from = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    if parts.is_empty() {
        return None;
    }
    parts.push(&t[from..]);
    Some(parts)
}

impl Unit {
    fn value(&self, name: &str) -> Option<Option<&str>> {
        if self.undefs.iter().any(|u| u == name) {
            return Some(None);
        }
        self.defines
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, v)| Some(v.as_str()))
    }

    /// Truth of a preprocessor condition from the command-line macros alone; None when the text, or a macro it names,
    /// is not decided by them (a macro a header defines is not known here).
    pub fn condition(&self, text: &str) -> Option<bool> {
        let t = text.trim();
        for (op, absorbing) in [("||", true), ("&&", false)] {
            if let Some(parts) = split_top(t, op) {
                let mut unknown = false;
                for p in parts {
                    match self.condition(p) {
                        Some(b) if b == absorbing => return Some(absorbing),
                        Some(_) => {}
                        None => unknown = true,
                    }
                }
                return if unknown { None } else { Some(!absorbing) };
            }
        }
        if let Some(rest) = t.strip_prefix('!') {
            return self.condition(rest).map(|b| !b);
        }
        if let Some(inner) = t.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
            return self.condition(inner);
        }
        let name = t.strip_prefix("defined").map(|r| {
            r.trim()
                .trim_start_matches('(')
                .trim_end_matches(')')
                .trim()
        });
        if let Some(n) = name {
            return self.value(n).map(|v| v.is_some());
        }
        if t.chars().all(|c| c.is_alphanumeric() || c == '_') && !t.is_empty() {
            return match self.value(t)? {
                None => Some(false),
                Some(v) => v.parse::<i64>().ok().map(|n| n != 0),
            };
        }
        None
    }

    pub fn defined(&self, name: &str) -> Option<bool> {
        self.value(name).map(|v| v.is_some())
    }
}
