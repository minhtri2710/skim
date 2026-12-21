//! The files of a tsconfig.json as TypeScript 5.9 lists them: the include/exclude specs as regular expressions over a
//! directory walk (matchFiles with the Node system host) and the extension priority rules of getFileNamesFromConfigSpecs.
use indexmap::IndexMap;
use tsrs_core::tspath;

use skim_core::js;
use skim_core::jsre::JsRegex;

const ALL_SUPPORTED: &[&[&str]] = &[
    &[".ts", ".tsx", ".d.ts", ".js", ".jsx"],
    &[".cts", ".d.cts", ".cjs"],
    &[".mts", ".d.mts", ".mjs"],
];
const TS_SUPPORTED: &[&[&str]] = &[
    &[".ts", ".tsx", ".d.ts"],
    &[".cts", ".d.cts"],
    &[".mts", ".d.mts"],
];
const EXTENSIONS_TO_REMOVE: &[&str] = &[
    ".d.ts", ".d.mts", ".d.cts", ".mjs", ".mts", ".cjs", ".cts", ".ts", ".js", ".tsx", ".jsx",
    ".json",
];
const IMPLICIT_EXCLUDE: &str = "(?!(?:node_modules|bower_components|jspm_packages)(?:/|$))";

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Usage {
    Files,
    Directories,
    Exclude,
}

impl Usage {
    fn single_asterisk(self) -> &'static str {
        match self {
            Usage::Files => "(?:[^./]|(?:\\.(?!min\\.js$))?)*",
            _ => "[^/]*",
        }
    }

    fn double_asterisk(self) -> String {
        match self {
            Usage::Exclude => "(?:/.+?)?".to_string(),
            _ => format!("(?:/{IMPLICIT_EXCLUDE}[^/.][^/]*)*?"),
        }
    }
}

/// The validated specs of a config, after `${configDir}` substitution.
pub(super) struct Specs {
    pub files: Vec<String>,
    pub include: Option<Vec<String>>,
    pub exclude: Option<Vec<String>>,
}

/// fileExtensionIs: a proper suffix.
pub(super) fn has_extension(path: &str, ext: &str) -> bool {
    path.len() > ext.len() && path.ends_with(ext)
}

fn has_one_of(path: &str, exts: &[&str]) -> bool {
    exts.iter().any(|e| has_extension(path, e))
}

/// changeExtension over TypeScript's extensionsToRemove (the first listed extension the path ends with).
fn change_extension(path: &str, ext: &str) -> String {
    for e in EXTENSIONS_TO_REMOVE {
        if path.len() >= e.len() && path.ends_with(e) {
            return format!("{}{ext}", &path[..path.len() - e.len()]);
        }
    }
    path.to_string()
}

fn is_regex_syntax(c: char) -> bool {
    matches!(
        c,
        '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/'
    )
}

/// component.replace(/[^\w\s/]/g, replaceWildcardCharacter); other escaped characters are identity escapes, written as
/// themselves.
fn replace_reserved(component: &str, usage: Usage) -> String {
    let mut out = String::new();
    for c in component.chars() {
        match c {
            '*' => out.push_str(usage.single_asterisk()),
            '?' => out.push_str("[^/]"),
            c if is_regex_syntax(c) => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

/// isImplicitGlob: no ".", "*" or "?" in the last component.
fn is_implicit_glob(last: &str) -> bool {
    !last.contains(['.', '*', '?'])
}

/// getSubPatternFromSpec.
pub(super) fn sub_pattern(spec: &str, base_path: &str, usage: Usage) -> Option<String> {
    let mut components = tspath::get_normalized_path_components(spec, base_path);
    let last = components.last().cloned().unwrap_or_default();
    if usage != Usage::Exclude && last == "**" {
        return None;
    }
    components[0] = tspath::remove_trailing_directory_separator(&components[0]).to_string();
    if is_implicit_glob(&last) {
        components.push("**".into());
        components.push("*".into());
    }
    let mut sub = String::new();
    let mut written = false;
    let mut optional = 0;
    for component in &components {
        if component == "**" {
            sub.push_str(&usage.double_asterisk());
        } else {
            if usage == Usage::Directories {
                sub.push_str("(?:");
                optional += 1;
            }
            if written {
                sub.push('/');
            }
            if usage != Usage::Exclude {
                let mut pattern = String::new();
                let mut rest = component.as_str();
                if let Some(r) = rest.strip_prefix('*') {
                    pattern.push_str("(?:[^./]");
                    pattern.push_str(usage.single_asterisk());
                    pattern.push_str(")?");
                    rest = r;
                } else if let Some(r) = rest.strip_prefix('?') {
                    pattern.push_str("[^./]");
                    rest = r;
                }
                pattern.push_str(&replace_reserved(rest, usage));
                if pattern != rest {
                    sub.push_str(IMPLICIT_EXCLUDE);
                }
                sub.push_str(&pattern);
            } else {
                sub.push_str(&replace_reserved(component, usage));
            }
        }
        written = true;
    }
    for _ in 0..optional {
        sub.push_str(")?");
    }
    Some(sub)
}

/// getRegularExpressionsForWildcards: None without specs; empty and unmatchable specs are left out.
pub(super) fn sub_patterns(specs: &[String], base_path: &str, usage: Usage) -> Option<Vec<String>> {
    if specs.is_empty() {
        return None;
    }
    Some(
        specs
            .iter()
            .filter(|s| !s.is_empty())
            .filter_map(|s| sub_pattern(s, base_path, usage))
            .filter(|p| !p.is_empty())
            .collect(),
    )
}

/// getRegularExpressionForWildcard.
fn joined_pattern(specs: &[String], base_path: &str, usage: Usage) -> Option<String> {
    let patterns = sub_patterns(specs, base_path, usage)?;
    if patterns.is_empty() {
        return None;
    }
    let alternatives = patterns
        .iter()
        .map(|p| format!("(?:{p})"))
        .collect::<Vec<_>>()
        .join("|");
    let terminator = if usage == Usage::Exclude {
        "(?:$|/)"
    } else {
        "$"
    };
    Some(format!("^(?:{alternatives}){terminator}"))
}

pub(super) fn regex(pattern: &str, case_sensitive: bool) -> JsRegex {
    JsRegex::new(pattern, if case_sensitive { "" } else { "i" })
        .unwrap_or_else(|e| panic!("file spec pattern {pattern}: {e}"))
}

fn compare_case_insensitive(a: &str, b: &str) -> std::cmp::Ordering {
    if a == b {
        return std::cmp::Ordering::Equal;
    }
    js::cmp_utf16(&js::to_upper(a), &js::to_upper(b))
}

fn equal_case_insensitive(a: &str, b: &str) -> bool {
    a == b || js::to_upper(a) == js::to_upper(b)
}

/// containsPath(parent, child, currentDirectory, ignoreCase).
fn contains_path(parent: &str, child: &str, cwd: &str, ignore_case: bool) -> bool {
    let parent = tspath::combine_paths(cwd, &[parent]);
    let child = tspath::combine_paths(cwd, &[child]);
    if parent == child {
        return true;
    }
    let pc = tspath::get_normalized_path_components(&parent, "");
    let cc = tspath::get_normalized_path_components(&child, "");
    if cc.len() < pc.len() {
        return false;
    }
    pc.iter().zip(&cc).enumerate().all(|(i, (a, b))| {
        if i == 0 || ignore_case {
            equal_case_insensitive(a, b)
        } else {
            a == b
        }
    })
}

/// getIncludeBasePath.
fn include_base_path(absolute: &str) -> String {
    match absolute.find(['*', '?']) {
        None => {
            if !tspath::has_extension(absolute) {
                absolute.to_string()
            } else {
                tspath::remove_trailing_directory_separator(&tspath::get_directory_path(absolute))
                    .to_string()
            }
        }
        Some(offset) => match absolute[..=offset].rfind('/') {
            Some(slash) => absolute[..slash].to_string(),
            None => String::new(),
        },
    }
}

/// getBasePaths.
fn base_paths(path: &str, includes: &[String], case_sensitive: bool) -> Vec<String> {
    let mut bases = vec![path.to_string()];
    let mut include_bases: Vec<String> = includes
        .iter()
        .map(|include| {
            let absolute = if tspath::is_rooted_disk_path(include) {
                include.clone()
            } else {
                tspath::normalize_path(&tspath::combine_paths(path, &[include]))
            };
            include_base_path(&absolute)
        })
        .collect();
    if case_sensitive {
        include_bases.sort_by(|a, b| js::cmp_utf16(a, b));
    } else {
        include_bases.sort_by(|a, b| compare_case_insensitive(a, b));
    }
    for include_base in include_bases {
        if bases
            .iter()
            .all(|b| !contains_path(b, &include_base, path, !case_sensitive))
        {
            bases.push(include_base);
        }
    }
    bases
}

fn realpath(path: &str) -> String {
    std::fs::canonicalize(path)
        .map_or_else(|_| path.to_string(), |p| p.to_string_lossy().into_owned())
}

/// The Node system host's getAccessibleFileSystemEntries: symbolic links followed, sorted names.
fn entries(path: &str) -> (Vec<String>, Vec<String>) {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let Ok(read) = std::fs::read_dir(if path.is_empty() { "." } else { path }) else {
        return (files, dirs);
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let (is_file, is_dir) = if file_type.is_symlink() {
            match std::fs::metadata(tspath::combine_paths(path, &[&name])) {
                Ok(m) => (m.is_file(), m.is_dir()),
                Err(_) => continue,
            }
        } else {
            (file_type.is_file(), file_type.is_dir())
        };
        if is_file {
            files.push(name);
        } else if is_dir {
            dirs.push(name);
        }
    }
    files.sort_by(|a, b| js::cmp_utf16(a, b));
    dirs.sort_by(|a, b| js::cmp_utf16(a, b));
    (files, dirs)
}

struct Walk<'a> {
    extensions: &'a [&'a str],
    include_files: Option<Vec<JsRegex>>,
    include_dirs: Option<JsRegex>,
    exclude: Option<JsRegex>,
    results: Vec<Vec<String>>,
    visited: std::collections::HashSet<String>,
    case_sensitive: bool,
}

impl Walk<'_> {
    fn visit(&mut self, path: &str, absolute: &str) {
        let canonical = tspath::get_canonical_file_name(&realpath(absolute), self.case_sensitive);
        if !self.visited.insert(canonical) {
            return;
        }
        let (files, dirs) = entries(path);
        for current in &files {
            let name = tspath::combine_paths(path, &[current]);
            let absolute_name = tspath::combine_paths(absolute, &[current]);
            if !has_one_of(&name, self.extensions) {
                continue;
            }
            if self
                .exclude
                .as_ref()
                .is_some_and(|re| re.test(&absolute_name))
            {
                continue;
            }
            match &self.include_files {
                None => self.results[0].push(name),
                Some(res) => {
                    if let Some(i) = res.iter().position(|re| re.test(&absolute_name)) {
                        self.results[i].push(name);
                    }
                }
            }
        }
        for current in &dirs {
            let name = tspath::combine_paths(path, &[current]);
            let absolute_name = tspath::combine_paths(absolute, &[current]);
            if self
                .include_dirs
                .as_ref()
                .is_none_or(|re| re.test(&absolute_name))
                && self
                    .exclude
                    .as_ref()
                    .is_none_or(|re| !re.test(&absolute_name))
            {
                self.visit(&name, &absolute_name);
            }
        }
    }
}

/// matchFiles over the file system, without a depth limit; `path` is absolute.
fn match_files(
    path: &str,
    extensions: &[&str],
    excludes: &[String],
    includes: &[String],
    case_sensitive: bool,
) -> Vec<String> {
    let path = tspath::normalize_path(path);
    let include_files = sub_patterns(includes, &path, Usage::Files).map(|ps| {
        ps.iter()
            .map(|p| regex(&format!("^{p}$"), case_sensitive))
            .collect::<Vec<_>>()
    });
    let results = match &include_files {
        Some(res) => vec![Vec::new(); res.len()],
        None => vec![Vec::new()],
    };
    let mut walk = Walk {
        extensions,
        include_dirs: joined_pattern(includes, &path, Usage::Directories)
            .map(|p| regex(&p, case_sensitive)),
        exclude: joined_pattern(excludes, &path, Usage::Exclude).map(|p| regex(&p, case_sensitive)),
        include_files,
        results,
        visited: std::collections::HashSet::new(),
        case_sensitive,
    };
    for base in base_paths(&path, includes, case_sensitive) {
        let absolute = tspath::combine_paths(&path, &[&base]);
        walk.visit(&base, &absolute);
    }
    walk.results.into_iter().flatten().collect()
}

fn extension_group<'g>(file: &str, groups: &'g [&'g [&'g str]]) -> Option<&'g [&'g str]> {
    groups.iter().copied().find(|g| has_one_of(file, g))
}

fn has_higher_priority(
    file: &str,
    literal: &IndexMap<String, String>,
    wildcard: &IndexMap<String, String>,
    groups: &[&[&str]],
    key: &dyn Fn(&str) -> String,
) -> bool {
    let Some(group) = extension_group(file, groups) else {
        return false;
    };
    for ext in group {
        if has_extension(file, ext) && (*ext != ".ts" || !has_extension(file, ".d.ts")) {
            return false;
        }
        let higher = key(&change_extension(file, ext));
        if literal.contains_key(&higher) || wildcard.contains_key(&higher) {
            if *ext == ".d.ts" && (has_extension(file, ".js") || has_extension(file, ".jsx")) {
                continue;
            }
            return true;
        }
    }
    false
}

fn remove_lower_priority(
    file: &str,
    wildcard: &mut IndexMap<String, String>,
    groups: &[&[&str]],
    key: &dyn Fn(&str) -> String,
) {
    let Some(group) = extension_group(file, groups) else {
        return;
    };
    for ext in group.iter().rev() {
        if has_extension(file, ext) {
            return;
        }
        wildcard.shift_remove(&key(&change_extension(file, ext)));
    }
}

/// getFileNamesFromConfigSpecs (no extra file extensions).
pub(super) fn file_names(
    specs: &Specs,
    base_path: &str,
    allow_js: bool,
    resolve_json_module: bool,
    case_sensitive: bool,
) -> Vec<String> {
    let base_path = tspath::normalize_path(base_path);
    let key = |f: &str| tspath::get_canonical_file_name(f, case_sensitive);
    let mut literal: IndexMap<String, String> = IndexMap::new();
    let mut wildcard: IndexMap<String, String> = IndexMap::new();
    let mut json: IndexMap<String, String> = IndexMap::new();
    let groups = if allow_js {
        ALL_SUPPORTED
    } else {
        TS_SUPPORTED
    };
    let mut extensions: Vec<&str> = groups.iter().flat_map(|g| g.iter().copied()).collect();
    if resolve_json_module {
        extensions.push(".json");
    }
    for f in &specs.files {
        let file = tspath::get_normalized_absolute_path(f, &base_path);
        literal.insert(key(&file), file);
    }
    if let Some(include) = specs.include.as_ref().filter(|i| !i.is_empty()) {
        let mut json_includes: Option<Vec<JsRegex>> = None;
        for file in match_files(
            &base_path,
            &extensions,
            specs.exclude.as_deref().unwrap_or(&[]),
            include,
            case_sensitive,
        ) {
            if has_extension(&file, ".json") {
                let res = json_includes.get_or_insert_with(|| {
                    let includes: Vec<String> = include
                        .iter()
                        .filter(|s| s.ends_with(".json"))
                        .cloned()
                        .collect();
                    sub_patterns(&includes, &base_path, Usage::Files).map_or_else(Vec::new, |ps| {
                        ps.iter()
                            .map(|p| regex(&format!("^{p}$"), case_sensitive))
                            .collect()
                    })
                });
                if res.iter().any(|re| re.test(&file)) {
                    let k = key(&file);
                    if !literal.contains_key(&k) && !json.contains_key(&k) {
                        json.insert(k, file);
                    }
                }
                continue;
            }
            if has_higher_priority(&file, &literal, &wildcard, groups, &key) {
                continue;
            }
            remove_lower_priority(&file, &mut wildcard, groups, &key);
            let k = key(&file);
            if !literal.contains_key(&k) && !wildcard.contains_key(&k) {
                wildcard.insert(k, file);
            }
        }
    }
    literal
        .into_values()
        .chain(wildcard.into_values())
        .chain(json.into_values())
        .collect()
}
