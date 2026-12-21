//! Static monorepo and framework conventions for the unused rules: workspace package globs (pnpm-workspace.yaml and
//! package.json "workspaces"), turbo.json, angular.json, GitHub Actions workflows and the route directories of Astro,
//! SvelteKit, Remix and Cypress. Everything is read from the files' text: no tool runs.

use std::collections::HashSet;

use super::config_ast::{ConfigFacts, parse_jsonc};
use skim_core::js::{self, Object, Value};
use skim_core::jsre::JsRegex;

/// Files whose facts come from here rather than from the tool-config reader.
pub fn is_convention_file(file: &str) -> bool {
    skim_core::re!(r"(^|\/)(turbo\.jsonc?|angular\.json|\.github\/workflows\/[^/]+\.ya?ml)$")
        .test(file)
}

/// Whether a workflow file; its facts are repo-wide: CI runs the tools of every package.
pub fn is_workflow(file: &str) -> bool {
    skim_core::re!(r"(^|\/)\.github\/workflows\/[^/]+\.ya?ml$").test(file)
}

fn strings(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a.iter().flat_map(|x| strings(Some(x))).collect(),
        _ => Vec::new(),
    }
}

/// The package globs of a pnpm-workspace.yaml: its "packages" list.
pub fn pnpm_globs(text: &str) -> Vec<String> {
    match skim_core::yaml::parse(text) {
        Ok(Value::Object(o)) => strings(o.get("packages")),
        _ => Vec::new(),
    }
}

/// The package globs of a package.json: "workspaces" as a list or as { packages }.
pub fn manifest_globs(json: &Object) -> Vec<String> {
    match json.get("workspaces") {
        Some(Value::Object(o)) => strings(o.get("packages")),
        other => strings(other),
    }
}

/// A workspace glob as an anchored expression over directory paths without a trailing slash.
fn glob_regex(pattern: &str) -> Option<JsRegex> {
    let p = pattern.trim_start_matches("./").trim_end_matches('/');
    let mut out = String::from("^");
    let chars: Vec<char> = p.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' if chars.get(i + 1) == Some(&'*') => {
                if chars.get(i + 2) == Some(&'/') {
                    out.push_str("(?:.*/)?");
                    i += 3;
                } else {
                    out.push_str(".*");
                    i += 2;
                }
                continue;
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            c if c.is_ascii_alphanumeric() || c == '/' || c == '_' || c == '-' => out.push(c),
            c => {
                out.push('\\');
                out.push(c);
            }
        }
        i += 1;
    }
    out.push('$');
    JsRegex::new(&out, "").ok()
}

/// The directories ("a/b/", "" for the root) among dirs that globs, declared in the directory dir, select; a "!" glob
/// removes what the globs before it selected.
pub fn workspace_dirs(dir: &str, globs: &[String], dirs: &[&str]) -> HashSet<String> {
    let mut selected: HashSet<String> = HashSet::new();
    for g in globs {
        let (negated, glob) = match g.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, g.as_str()),
        };
        let Some(re) = glob_regex(&format!("{dir}{}", glob.trim_start_matches("./"))) else {
            continue;
        };
        for d in dirs {
            let bare = d.trim_end_matches('/');
            if bare.is_empty() || !re.test(bare) {
                continue;
            }
            if negated {
                selected.remove(*d);
            } else {
                selected.insert((*d).to_string());
            }
        }
    }
    selected
}

fn words_of(text: &str) -> Vec<String> {
    skim_core::re!(r#"[\s;&|()<>="'`]+"#)
        .split(text)
        .into_iter()
        .flatten()
        .filter(|w| !w.is_empty())
        .collect()
}

/// A file a command names, as a workspace file ("scripts/seed.ts" or "./scripts/seed.ts").
fn file_named(word: &str, known: &HashSet<String>) -> Option<String> {
    let clean = word.trim_start_matches("./");
    known.contains(clean).then(|| clean.to_string())
}

/// Entries and packages a convention file names; None for a file that is none or does not parse.
pub fn convention_facts(file: &str, text: &str, known: &HashSet<String>) -> Option<ConfigFacts> {
    if is_workflow(file) {
        return workflow_facts(text, known);
    }
    let base = crate::npath::basename(file);
    let dir = file[..file.len() - base.len()].to_string();
    match base.as_str() {
        // the tasks run the scripts of the packages (all of them are read as entries already); the file itself uses turbo
        "turbo.json" | "turbo.jsonc" => match parse_jsonc(file, text) {
            Some(Value::Object(o))
                if ["tasks", "pipeline", "extends"]
                    .iter()
                    .any(|k| o.get(k).is_some()) =>
            {
                Some(ConfigFacts {
                    entries: Vec::new(),
                    packages: vec!["turbo".to_string()],
                })
            }
            _ => None,
        },
        "angular.json" => angular_facts(&dir, text, known),
        _ => None,
    }
}

fn workflow_facts(text: &str, known: &HashSet<String>) -> Option<ConfigFacts> {
    let Ok(Value::Object(root)) = skim_core::yaml::parse(text) else {
        return None;
    };
    let mut commands: Vec<String> = Vec::new();
    if let Some(Value::Object(jobs)) = root.get("jobs") {
        for (_, job) in jobs.iter() {
            let Some(Value::Array(steps)) = job.as_object().and_then(|j| j.get("steps")) else {
                continue;
            };
            for step in steps {
                if let Some(Value::String(run)) = step.as_object().and_then(|s| s.get("run")) {
                    commands.push(run.clone());
                }
            }
        }
    }
    let mut entries = std::collections::BTreeSet::new();
    let mut packages = std::collections::BTreeSet::new();
    for word in commands.iter().flat_map(|c| words_of(c)) {
        if let Some(f) = file_named(&word, known) {
            entries.insert(f);
        } else if !word.starts_with('-') && !word.starts_with('$') {
            packages.insert(word);
        }
    }
    Some(ConfigFacts {
        entries: entries.into_iter().collect(),
        packages: packages.into_iter().collect(),
    })
}

/// Package name of a bare specifier: "@scope/name/sub" -> "@scope/name".
fn package_name(spec: &str) -> String {
    spec.split('/')
        .take(if spec.starts_with('@') { 2 } else { 1 })
        .collect::<Vec<_>>()
        .join("/")
}

const ANGULAR_FILE_KEYS: &[&str] = &[
    "main",
    "browser",
    "server",
    "polyfills",
    "test",
    "setupFile",
];

fn angular_facts(dir: &str, text: &str, known: &HashSet<String>) -> Option<ConfigFacts> {
    let Ok(Value::Object(root)) = js::parse_json(text) else {
        return None;
    };
    let mut entries = std::collections::BTreeSet::new();
    let mut packages = std::collections::BTreeSet::new();
    fn walk(
        v: &Value,
        dir: &str,
        known: &HashSet<String>,
        entries: &mut std::collections::BTreeSet<String>,
        packages: &mut std::collections::BTreeSet<String>,
    ) {
        match v {
            Value::Object(o) => {
                for (k, x) in o.iter() {
                    if k == "builder" || k == "executor" {
                        if let Value::String(b) = x
                            && let Some((pkg, _)) = b.split_once(':')
                        {
                            packages.insert(pkg.to_string());
                        }
                    } else if ANGULAR_FILE_KEYS.contains(&k.as_str())
                        && !matches!(x, Value::Object(_))
                    {
                        for p in strings(Some(x)) {
                            let path = format!("{dir}{}", p.trim_start_matches("./"));
                            if known.contains(&path) {
                                entries.insert(path);
                            } else if k == "polyfills" && !p.starts_with(['.', '/']) {
                                // polyfills also name packages ("zone.js", "@angular/localize/init")
                                packages.insert(package_name(&p));
                            }
                        }
                    } else if matches!(k.as_str(), "assets" | "scripts" | "styles") {
                        for p in strings(Some(x)) {
                            let path = format!("{dir}{}", p.trim_start_matches("./"));
                            if known.contains(&path) {
                                entries.insert(path);
                            }
                        }
                    } else {
                        walk(x, dir, known, entries, packages);
                    }
                }
            }
            Value::Array(a) => {
                for x in a {
                    walk(x, dir, known, entries, packages);
                }
            }
            _ => {}
        }
    }
    walk(
        &Value::Object(root),
        dir,
        known,
        &mut entries,
        &mut packages,
    );
    Some(ConfigFacts {
        entries: entries.into_iter().collect(),
        packages: packages.into_iter().collect(),
    })
}

struct Framework {
    /// A dependency name that selects the framework; a trailing slash selects a scope.
    dependency: &'static str,
}

const SOURCE: &str = r"[cm]?[jt]sx?";

fn frameworks() -> [(Framework, String); 5] {
    let f = |dependency| Framework { dependency };
    [
        (
            f("astro"),
            format!(
                r"^(src/pages/.+\.{SOURCE}|src/(content/config|content\.config|middleware|actions/index)\.{SOURCE})$"
            ),
        ),
        (
            f("@sveltejs/kit"),
            format!(
                r"^(src/routes/.+\.{SOURCE}|src/(hooks(\.(server|client))?|service-worker)\.{SOURCE}|src/params/[^/]+\.{SOURCE})$"
            ),
        ),
        (
            f("@remix-run/"),
            format!(
                r"^(app/routes/.+\.{SOURCE}|app/(root|routes|entry\.client|entry\.server)\.{SOURCE})$"
            ),
        ),
        (
            f("@react-router/"),
            format!(
                r"^(app/routes/.+\.{SOURCE}|app/(root|routes|entry\.client|entry\.server)\.{SOURCE})$"
            ),
        ),
        (
            f("cypress"),
            format!(r"^(cypress/(e2e|component|support|plugins)/.+\.{SOURCE}|.+\.cy\.{SOURCE})$"),
        ),
    ]
}

/// The files of a package (directory dir, dependency names deps) that its frameworks load by convention.
pub fn framework_entries(dir: &str, deps: &HashSet<String>, files: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for (framework, pattern) in frameworks() {
        let selected = deps.iter().any(|d| {
            if framework.dependency.ends_with('/') {
                d.starts_with(framework.dependency)
            } else {
                d == framework.dependency
            }
        });
        if !selected {
            continue;
        }
        let Ok(re) = JsRegex::new(&pattern, "") else {
            continue;
        };
        out.extend(
            files
                .iter()
                .filter(|f| f.strip_prefix(dir).is_some_and(|rel| re.test(rel)))
                .cloned(),
        );
    }
    out
}
