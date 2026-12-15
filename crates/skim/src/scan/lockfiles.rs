//! Pinned packages of lockfiles (src/scan/lockfiles.ts), each ecosystem parsed from its own format.

use std::collections::{HashMap, HashSet};

use super::basename;
use crate::js::{self, Value};

/// OSV ecosystem names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ecosystem {
    Npm,
    PyPi,
    Go,
    Crates,
    RubyGems,
}

impl Ecosystem {
    pub fn osv_name(self) -> &'static str {
        match self {
            Ecosystem::Npm => "npm",
            Ecosystem::PyPi => "PyPI",
            Ecosystem::Go => "Go",
            Ecosystem::Crates => "crates.io",
            Ecosystem::RubyGems => "RubyGems",
        }
    }

    pub fn from_osv_name(name: &str) -> Option<Self> {
        [
            Ecosystem::Npm,
            Ecosystem::PyPi,
            Ecosystem::Go,
            Ecosystem::Crates,
            Ecosystem::RubyGems,
        ]
        .into_iter()
        .find(|e| e.osv_name() == name)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LockedPackage {
    pub ecosystem: Ecosystem,
    pub name: String,
    pub version: String,
    /// Lockfile (logical path) and the line that pins the package.
    pub file: String,
    pub line: i64,
}

struct Row {
    name: String,
    version: String,
    line: i64,
}

type Parser = fn(&str) -> Result<Vec<Row>, String>;

/// Line (1-based) of the first occurrence of each JSON object key, for locating packages in JSON lockfiles.
fn key_lines(text: &str) -> HashMap<String, i64> {
    let mut out = HashMap::new();
    for (i, l) in crate::re!(r"\r?\n")
        .split(text)
        .into_iter()
        .map(Option::unwrap_or_default)
        .enumerate()
    {
        if let Some(m) = crate::re!(r#"^\s*"((?:[^"\\]|\\.)*)"\s*:"#).exec(&l) {
            out.entry(m.get(1).unwrap_or_default())
                .or_insert(i as i64 + 1);
        }
    }
    out
}

/// "@scope/name@1.2.3" -> ["@scope/name", "1.2.3"].
fn split_at(spec: &str) -> (String, String) {
    match spec.rfind('@') {
        Some(i) if i > 0 => (spec[..i].to_string(), spec[i + 1..].to_string()),
        _ => (spec.to_string(), String::new()),
    }
}

fn semverish(v: &str) -> bool {
    crate::re!(r"^\d+(\.\d+)*([-+.][\w.+-]*)?$").test(v)
}

fn obj_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(key))
}

fn package_lock(text: &str) -> Result<Vec<Row>, String> {
    let json = js::parse_json(text)?;
    let lines = key_lines(text);
    let mut out = Vec::new();
    if let Some(packages) = obj_get(&json, "packages").and_then(Value::as_object) {
        for (key, p) in packages.iter() {
            let version = obj_get(p, "version").and_then(Value::as_str).unwrap_or("");
            let link = matches!(obj_get(p, "link"), Some(Value::Bool(true)));
            if key.is_empty() || link || version.is_empty() || !key.contains("node_modules/") {
                continue;
            }
            let name = match obj_get(p, "name").and_then(Value::as_str) {
                Some(n) if !n.is_empty() => n.to_string(),
                _ => key[key.rfind("node_modules/").unwrap() + "node_modules/".len()..].to_string(),
            };
            out.push(Row {
                name,
                version: version.to_string(),
                line: lines.get(&key).copied().unwrap_or(1),
            });
        }
        return Ok(out);
    }
    // lockfileVersion 1: nested dependencies
    fn walk(deps: Option<&Value>, lines: &HashMap<String, i64>, out: &mut Vec<Row>) {
        let Some(deps) = deps.and_then(Value::as_object) else {
            return;
        };
        for (name, d) in deps.iter() {
            if let Some(v) = obj_get(d, "version")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty() && semverish(v))
            {
                out.push(Row {
                    line: lines.get(&name).copied().unwrap_or(1),
                    name: name.clone(),
                    version: v.to_string(),
                });
            }
            walk(obj_get(d, "dependencies"), lines, out);
        }
    }
    walk(obj_get(&json, "dependencies"), &lines, &mut out);
    Ok(out)
}

/// JSON with comments and trailing commas (bun.lock) to JSON.
fn strip_jsonc(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '"' => {
                let mut j = i + 1;
                while j < c.len() && c[j] != '"' {
                    j += if c[j] == '\\' { 2 } else { 1 };
                }
                out.extend(&c[i..(j + 1).min(c.len())]);
                i = j;
            }
            '/' if c.get(i + 1) == Some(&'/') => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
                out.push('\n');
                continue;
            }
            '/' if c.get(i + 1) == Some(&'*') => {
                match (i + 2..c.len().saturating_sub(1)).find(|&k| c[k] == '*' && c[k + 1] == '/') {
                    Some(end) => i = end + 1,
                    None => i = c.len(),
                }
            }
            ',' => {
                let mut j = i + 1;
                while j < c.len() && c[j].is_whitespace() {
                    j += 1;
                }
                if !matches!(c.get(j), Some('}') | Some(']')) {
                    out.push(',');
                }
            }
            ch => out.push(ch),
        }
        i += 1;
    }
    out
}

fn bun_lock(text: &str) -> Result<Vec<Row>, String> {
    let json = js::parse_json(&strip_jsonc(text))?;
    let lines = key_lines(text);
    let mut out = Vec::new();
    if let Some(packages) = obj_get(&json, "packages").and_then(Value::as_object) {
        for (key, entry) in packages.iter() {
            let spec = entry
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .unwrap_or("");
            let (name, version) = split_at(spec);
            if semverish(&version) {
                out.push(Row {
                    name,
                    version,
                    line: lines.get(&key).copied().unwrap_or(1),
                });
            }
        }
    }
    Ok(out)
}

fn yarn_lock(text: &str) -> Result<Vec<Row>, String> {
    struct Cur {
        name: String,
        line: i64,
        local: bool,
    }
    let mut out = Vec::new();
    let mut cur: Option<Cur> = None;
    for (i, l) in split_lines_raw(text).iter().enumerate() {
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let indented = l.chars().next().is_some_and(js::is_js_whitespace);
        if !indented && l.ends_with(':') {
            let head = &l[..l.len() - 1];
            let first = js::trim(head.split(',').next().unwrap_or(""))
                .trim_matches('"')
                .to_string();
            cur = if first == "__metadata" {
                None
            } else {
                let at = first
                    .char_indices()
                    .skip(1)
                    .find(|(_, c)| *c == '@')
                    .map(|(k, _)| k);
                // JS slice(0, indexOf("@", 1)): a missing "@" drops the last character
                let name = match at {
                    Some(k) => first[..k].to_string(),
                    None => first
                        .chars()
                        .take(first.chars().count().saturating_sub(1))
                        .collect(),
                };
                Some(Cur {
                    name,
                    line: i as i64 + 1,
                    local: false,
                })
            };
            continue;
        }
        let Some(c) = cur.as_mut() else { continue };
        if crate::re!(r"^\s+resolution:.*@(workspace|link|portal|file):").test(l) {
            c.local = true;
        }
        if let Some(v) = crate::re!(r#"^\s+version:?\s+"?([^"\s]+)"?"#)
            .exec(l)
            .and_then(|m| m.get(1))
            && !c.local
            && semverish(&v)
        {
            out.push(Row {
                name: c.name.clone(),
                version: v,
                line: c.line,
            });
        }
    }
    Ok(out)
}

fn split_lines_raw(text: &str) -> Vec<String> {
    crate::re!(r"\r?\n")
        .split(text)
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect()
}

fn pnpm_lock(text: &str) -> Result<Vec<Row>, String> {
    let doc = crate::yaml::parse(text)?;
    let keys: Vec<String> = obj_get(&doc, "packages")
        .and_then(Value::as_object)
        .map(|o| o.keys())
        .unwrap_or_default();
    let mut lines: HashMap<String, i64> = HashMap::new();
    for (i, l) in split_lines_raw(text).iter().enumerate() {
        if let Some(k) = crate::re!(r#"^ {2}['"]?([^'"\s][^'"]*?)['"]?:\s*$"#)
            .exec(l)
            .and_then(|m| m.get(1))
        {
            lines.entry(k).or_insert(i as i64 + 1);
        }
    }
    let mut out = Vec::new();
    for key in keys {
        let k = crate::re!(r"\(.*$").replace_first(&key, "");
        let mut k = k.strip_prefix('/').map(str::to_string).unwrap_or(k);
        let (name, version);
        if !k.char_indices().skip(1).any(|(_, c)| c == '@') {
            // lockfile v5: name/version, peer suffix after "_"
            let i = k.rfind('/').map_or(-1, |i| i as i64);
            name = if i < 0 {
                k[..k.len().saturating_sub(1)].to_string()
            } else {
                k[..i as usize].to_string()
            };
            let tail = if i < 0 {
                k.as_str()
            } else {
                &k[i as usize + 1..]
            };
            version = tail.split('_').next().unwrap_or("").to_string();
        } else {
            k = k.split('_').next().unwrap_or("").to_string();
            (name, version) = split_at(&k);
        }
        if semverish(&version) && !name.is_empty() {
            out.push(Row {
                name,
                version,
                line: lines.get(&key).copied().unwrap_or(1),
            });
        }
    }
    Ok(out)
}

fn requirements(text: &str) -> Result<Vec<Row>, String> {
    Ok(split_lines_raw(text)
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            let m =
                crate::re!(r"^\s*([A-Za-z0-9][A-Za-z0-9._-]*)(\[[^\]]*\])?\s*===?\s*([^\s;#\\,]+)")
                    .exec(l)?;
            Some(Row {
                name: m.get(1)?,
                version: m.get(3)?,
                line: i as i64 + 1,
            })
        })
        .collect())
}

/// [[package]] tables of a TOML lockfile (poetry.lock, Cargo.lock), read line by line.
fn toml_packages(text: &str, require_source: bool) -> Vec<Row> {
    struct Cur {
        name: Option<String>,
        version: Option<String>,
        line: i64,
        source: bool,
    }
    fn flush(cur: &Option<Cur>, require_source: bool, out: &mut Vec<Row>) {
        if let Some(Cur {
            name: Some(n),
            version: Some(v),
            line,
            source,
        }) = cur
            && !n.is_empty()
            && !v.is_empty()
            && (!require_source || *source)
        {
            out.push(Row {
                name: n.clone(),
                version: v.clone(),
                line: *line,
            });
        }
    }
    let mut out = Vec::new();
    let mut cur: Option<Cur> = None;
    for (i, l) in split_lines_raw(text).iter().enumerate() {
        if crate::re!(r"^\[\[package\]\]\s*$").test(l) {
            flush(&cur, require_source, &mut out);
            cur = Some(Cur {
                name: None,
                version: None,
                line: i as i64 + 1,
                source: false,
            });
            continue;
        }
        if l.starts_with('[') {
            flush(&cur, require_source, &mut out);
            cur = None;
            continue;
        }
        let Some(c) = cur.as_mut() else { continue };
        if let Some(m) = crate::re!(r#"^(name|version|source)\s*=\s*"([^"]*)""#).exec(l) {
            let val = m.get(2).unwrap_or_default();
            match m.get(1).as_deref() {
                Some("name") => {
                    c.name = Some(val);
                    c.line = i as i64 + 1;
                }
                Some("version") => c.version = Some(val),
                _ => c.source = true,
            }
        }
    }
    flush(&cur, require_source, &mut out);
    out
}

fn go_sum(text: &str) -> Result<Vec<Row>, String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (i, l) in split_lines_raw(text).iter().enumerate() {
        let Some(m) = crate::re!(r"^(\S+)\s+(v[^\s/]+)(\/go\.mod)?\s+h1:").exec(l) else {
            continue;
        };
        let (name, version) = (m.get(1).unwrap_or_default(), m.get(2).unwrap_or_default());
        if !seen.insert(format!("{name}@{version}")) {
            continue;
        }
        out.push(Row {
            name,
            version: version
                .strip_suffix("+incompatible")
                .unwrap_or(&version)
                .to_string(),
            line: i as i64 + 1,
        });
    }
    Ok(out)
}

fn gemfile_lock(text: &str) -> Result<Vec<Row>, String> {
    let mut out = Vec::new();
    let mut section = String::new();
    let mut in_specs = false;
    for (i, l) in split_lines_raw(text).iter().enumerate() {
        if l.chars().next().is_some_and(|c| !js::is_js_whitespace(c)) {
            section = js::trim(l).to_string();
            in_specs = false;
            continue;
        }
        if section != "GEM" {
            continue;
        }
        if l.starts_with("  specs:") {
            in_specs = true;
        } else if crate::re!(r"^ {2}\S").test(l) {
            in_specs = false;
        }
        if !in_specs {
            continue;
        }
        if let Some(m) = crate::re!(r"^ {4}([\w.-]+) \(([^)]+)\)\s*$").exec(l) {
            let v = m.get(2).unwrap_or_default();
            out.push(Row {
                name: m.get(1).unwrap_or_default(),
                version: v.split('-').next().unwrap_or("").to_string(),
                line: i as i64 + 1,
            });
        }
    }
    Ok(out)
}

fn lockfile_kind(name: &str) -> Option<(Ecosystem, Parser)> {
    Some(match name {
        "package-lock.json" | "npm-shrinkwrap.json" => (Ecosystem::Npm, package_lock),
        "bun.lock" => (Ecosystem::Npm, bun_lock),
        "yarn.lock" => (Ecosystem::Npm, yarn_lock),
        "pnpm-lock.yaml" => (Ecosystem::Npm, pnpm_lock),
        "poetry.lock" => (Ecosystem::PyPi, |t| Ok(toml_packages(t, false))),
        "go.sum" => (Ecosystem::Go, go_sum),
        "Cargo.lock" => (Ecosystem::Crates, |t| Ok(toml_packages(t, true))),
        "Gemfile.lock" => (Ecosystem::RubyGems, gemfile_lock),
        n if crate::re!(r"^requirements([\w.-]*)\.txt$").test(n) => (Ecosystem::PyPi, requirements),
        _ => return None,
    })
}

pub fn is_lockfile(file: &str) -> bool {
    lockfile_kind(basename(file)).is_some()
}

/// Pinned packages of one lockfile, deduplicated by name and version; an error with the file name on malformed input.
pub fn parse_lockfile(file: &str, text: &str) -> Result<Vec<LockedPackage>, String> {
    let Some((ecosystem, parse)) = lockfile_kind(basename(file)) else {
        return Ok(Vec::new());
    };
    let rows = parse(text).map_err(|e| format!("cannot parse {file}: {e}"))?;
    let mut seen = HashSet::new();
    let mut out: Vec<LockedPackage> = Vec::new();
    for r in rows {
        if !seen.insert(format!("{}@{}", r.name, r.version)) {
            continue;
        }
        out.push(LockedPackage {
            ecosystem,
            name: r.name,
            version: r.version,
            file: file.to_string(),
            line: r.line,
        });
    }
    out.sort_by(|a, b| {
        js::cmp_utf16(&a.name, &b.name).then_with(|| js::cmp_utf16(&a.version, &b.version))
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(file: &str, text: &str) -> Vec<String> {
        parse_lockfile(file, text)
            .unwrap()
            .into_iter()
            .map(|p| format!("{}@{}:{}", p.name, p.version, p.line))
            .collect()
    }

    #[test]
    fn package_lock_v3_skips_links_and_root() {
        let t = "{\n  \"packages\": {\n    \"\": {\"version\": \"1.0.0\"},\n    \"node_modules/a\": {\"version\": \"1.2.3\"},\n    \"node_modules/l\": {\"link\": true, \"version\": \"9.9.9\"},\n    \"node_modules/x/node_modules/@s/b\": {\"version\": \"2.0.0\"}\n  }\n}\n";
        assert_eq!(names("package-lock.json", t), ["@s/b@2.0.0:6", "a@1.2.3:4"]);
    }

    #[test]
    fn requirements_cargo_and_go() {
        assert_eq!(
            names(
                "requirements-dev.txt",
                "Flask[async]==2.0.1 ; python_version>'3'\n# c\nreq>=1\n"
            ),
            ["Flask@2.0.1:1"]
        );
        let cargo = "[[package]]\nname = \"a\"\nversion = \"1.0.0\"\nsource = \"registry+x\"\n\n[[package]]\nname = \"local\"\nversion = \"0.1.0\"\n";
        assert_eq!(names("Cargo.lock", cargo), ["a@1.0.0:2"]);
        let sum = "github.com/x/y v1.0.0 h1:a\ngithub.com/x/y v1.0.0/go.mod h1:b\ngithub.com/z/w v2.0.0+incompatible h1:c\n";
        assert_eq!(
            names("go.sum", sum),
            ["github.com/x/y@v1.0.0:1", "github.com/z/w@v2.0.0:3"]
        );
    }

    #[test]
    fn bun_lock_tolerates_jsonc_and_malformed_input_names_the_file() {
        let t = "{\n  \"packages\": {\n    \"left-pad\": [\"left-pad@1.3.0\", \"\", {}, \"sha\"] /* c */,\n  },\n}\n";
        assert_eq!(names("bun.lock", t), ["left-pad@1.3.0:3"]);
        assert!(
            parse_lockfile("package-lock.json", "{")
                .unwrap_err()
                .starts_with("cannot parse package-lock.json: ")
        );
    }

    #[test]
    fn yarn_and_pnpm_and_gem() {
        let y = "# yarn\n\"a@^1.0.0\", \"a@~1.1\":\n  version \"1.1.5\"\n\nlocal@workspace:.:\n  resolution: \"local@workspace:.\"\n  version: 0.0.0-use.local\n";
        assert_eq!(names("yarn.lock", y), ["a@1.1.5:2"]);
        let p = "lockfileVersion: '9.0'\npackages:\n  '@s/b@2.0.0':\n    resolution: {}\n  a@1.0.0(peer@1):\n    resolution: {}\n";
        assert_eq!(names("pnpm-lock.yaml", p), ["@s/b@2.0.0:3", "a@1.0.0:5"]);
        let g = "GEM\n  remote: x\n  specs:\n    rack (3.0.1-java)\n    json (2.6.0)\n\nPLATFORMS\n  ruby\n";
        assert_eq!(names("Gemfile.lock", g), ["json@2.6.0:5", "rack@3.0.1:4"]);
    }
}
