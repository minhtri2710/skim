//! .skim-rules.yaml: the zod schema of src/rules/config.ts over the zod port. The validated value is kept as the
//! JS value zod produced, so every reader (and the index salt, which serializes parts of it) sees the same shape.

use std::path::Path;

use crate::js::{self, Object, Value};
use crate::jsre::JsRegex;
use crate::zod::{self, Check, Issue, S, Seg, array, enum_of, object, record, str, strict};

pub const RULES_FILE: &str = ".skim-rules.yaml";

pub const LANGUAGES: &[&str] = &[
    "typescript",
    "javascript",
    "python",
    "go",
    "java",
    "rust",
    "ruby",
    "php",
    "csharp",
    "cpp",
    "c",
    "bash",
    "css",
    "kotlin",
    "swift",
    "scala",
    "lua",
    "dart",
    "elixir",
    "perl",
    "sql",
];
pub const DECORATOR_LANGUAGES: &[&str] = &["typescript", "javascript", "python", "java"];
pub const DEPENDENCY_TYPES: &[&str] = &[
    "local",
    "npm",
    "npm-dev",
    "npm-optional",
    "npm-peer",
    "npm-bundled",
    "npm-no-pkg",
    "npm-unknown",
    "core",
    "aliased",
    "type-only",
    "dynamic-import",
    "exotic-require",
    "unknown",
];
pub const EFFECT_KINDS: &[&str] = &[
    "http-out",
    "db-read",
    "db-write",
    "queue-publish",
    "queue-consume",
    "fs-write",
    "fs-read",
    "process",
];
pub const ENTRY_POINT_KINDS: &[&str] = &["http", "webhook", "queue", "cron", "cli"];
const PATTERN_LANGUAGES: &[&str] = &[
    "typescript",
    "javascript",
    "python",
    "go",
    "java",
    "rust",
    "ruby",
    "php",
    "csharp",
    "cpp",
    "c",
    "bash",
    "kotlin",
    "swift",
    "scala",
    "dart",
    "elixir",
    "lua",
];

const DEFAULT_TEST_FILES: &str = "(^|/)(test|tests|__tests__|spec)/|\\.(test|spec)\\.[cm]?[jt]sx?$|(^|/)(test_[^/]*|[^/]*_test|conftest)\\.py$";

/// A regex of a pattern rule's where clause; a leading (?i) makes it case-insensitive.
pub fn where_regex(s: &str) -> Result<JsRegex, String> {
    match s.strip_prefix("(?i)") {
        Some(r) => JsRegex::new(r, "i"),
        None => JsRegex::new(s, ""),
    }
}

fn regex() -> S {
    str().refine(
        |v| v.as_str().is_some_and(JsRegex::is_valid),
        "invalid regular expression",
    )
}
fn case_regex() -> S {
    str().refine(
        |v| v.as_str().is_some_and(|s| where_regex(s).is_ok()),
        "invalid regular expression",
    )
}
fn severity() -> S {
    enum_of(&["error", "warning", "note"])
}
fn sev_default(s: &str) -> S {
    severity().default(Value::str(s))
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}
fn rule_name_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| is_word(c) || c == '.' || c == '-')
}
fn rule_id_ok(s: &str) -> bool {
    s.chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}
fn metavar_ok(s: &str) -> bool {
    let s = s.strip_prefix('$').unwrap_or(s);
    s.chars()
        .next()
        .is_some_and(|c| c.is_ascii_uppercase() || c == '_')
        && s.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}
fn project_name_ok(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars().all(|c| is_word(c) || c == '.' || c == '-')
}

fn rule_name() -> S {
    str().check(Check::Regex(
        rule_name_ok,
        "use letters, digits, '.', '_' or '-'",
    ))
}
fn rule_id() -> S {
    str().check(Check::Regex(
        rule_id_ok,
        "use lowercase letters, digits and '-'",
    ))
}
fn probability() -> S {
    S::Num.check(Check::NumMin(0.0)).check(Check::NumMax(1.0))
}
fn int_min1() -> S {
    S::Int.check(Check::NumMin(1.0))
}

fn has(v: &Value, k: &str) -> bool {
    v.as_object().is_some_and(|o| o.contains_key(k))
}

fn custom(path: &[&str], message: String) -> Issue {
    Issue {
        path: path.iter().map(|s| Seg::Key(s.to_string())).collect(),
        code: "custom",
        message,
        cont: Some(true),
    }
}

fn from_condition() -> S {
    strict(vec![
        ("path", regex().optional()),
        ("pathNot", regex().optional()),
    ])
    .refine(
        |f| has(f, "path") || has(f, "pathNot"),
        "set from.path and/or from.pathNot",
    )
}

fn forbidden_from() -> S {
    strict(vec![
        ("path", regex().optional()),
        ("pathNot", regex().optional()),
        ("orphan", S::Literal(true).optional()),
    ])
    .refine(
        |f| has(f, "path") || has(f, "pathNot") || has(f, "orphan"),
        "set from.path, from.pathNot and/or from.orphan",
    )
}

fn dependency_types() -> S {
    let dep = S::WithError(Box::new(enum_of(DEPENDENCY_TYPES)), |input| {
        let shown = input
            .map(Value::to_json)
            .unwrap_or_else(|| "undefined".into());
        format!(
            "unknown dependency type {shown}; use one of {}",
            DEPENDENCY_TYPES.join(", ")
        )
    });
    array(dep).min(1)
}

fn target_shape() -> Vec<(&'static str, S)> {
    vec![
        ("path", regex().optional()),
        ("pathNot", regex().optional()),
        ("package", regex().optional()),
        ("dependencyTypes", dependency_types().optional()),
        ("dependencyTypesNot", dependency_types().optional()),
        ("couldNotResolve", S::Bool.optional()),
        ("moreThanOneDependencyType", S::Bool.optional()),
    ]
}

fn check_target(t: &Value, out: &mut Vec<Issue>) {
    if has(t, "path") && has(t, "package") {
        out.push(custom(
            &[],
            "set at most one of to.path or to.package".into(),
        ));
    }
    if t.as_object().is_none_or(Object::is_empty) {
        out.push(custom(&[], "set at least one condition on to".into()));
    }
}

fn forbidden_target() -> S {
    let mut shape = target_shape();
    shape.extend([
        ("circular", S::Literal(true).optional()),
        ("via", regex().optional()),
        ("viaNot", regex().optional()),
    ]);
    strict(shape).super_refine(|t, out| {
        check_target(t, out);
        let circular = t.as_object().and_then(|o| o.get("circular")) == Some(&Value::Bool(true));
        if circular && has(t, "package") {
            out.push(custom(
                &["package"],
                "a cycle runs through project files; drop to.package".into(),
            ));
        }
        if !circular && (has(t, "via") || has(t, "viaNot")) {
            out.push(custom(
                &["via"],
                "via and viaNot need to.circular: true".into(),
            ));
        }
    })
}

fn forbidden() -> S {
    strict(vec![
        ("name", rule_name()),
        ("severity", sev_default("error")),
        ("comment", str().optional()),
        ("from", forbidden_from()),
        ("to", forbidden_target().optional()),
    ])
    .super_refine(|r, out| {
        let orphan = r
            .as_object()
            .and_then(|o| o.get("from"))
            .and_then(Value::as_object)
            .is_some_and(|f| f.get("orphan") == Some(&Value::Bool(true)));
        if orphan && has(r, "to") {
            out.push(custom(&["to"], "an orphan has no imports; drop to".into()));
        }
        if !orphan && !has(r, "to") {
            out.push(custom(&["to"], "set to, or from.orphan: true".into()));
        }
    })
}

fn allowed() -> S {
    strict(vec![
        ("from", from_condition()),
        ("to", strict(target_shape()).super_refine(check_target)),
    ])
}

fn reachable() -> S {
    strict(vec![
        ("name", rule_name()),
        ("severity", sev_default("error")),
        ("comment", str().optional()),
        ("from", from_condition()),
        (
            "to",
            strict(vec![
                ("path", regex().optional()),
                ("pathNot", regex().optional()),
                ("via", regex().optional()),
                ("viaNot", regex().optional()),
            ])
            .refine(
                |t| has(t, "path") || has(t, "pathNot"),
                "set to.path and/or to.pathNot",
            ),
        ),
        ("allowed", S::Literal(false)),
    ])
}

fn sev_obj(s: &str) -> Value {
    let mut o = Object::new();
    o.insert("severity".into(), Value::str(s));
    Value::Object(o)
}

fn toggle(fallback: &str) -> S {
    strict(vec![("severity", sev_default(fallback))])
        .nullable()
        .default(sev_obj(fallback))
}

fn effect_rule() -> S {
    strict(vec![
        ("language", enum_of(LANGUAGES)),
        ("module", regex()),
        ("member", regex()),
        ("kind", enum_of(EFFECT_KINDS)),
        ("operation", str().min(1)),
        ("idempotent", S::Bool.default(Value::Bool(false))),
    ])
}

fn entry_point_rule() -> S {
    strict(vec![
        ("language", enum_of(LANGUAGES)),
        ("pattern", enum_of(&["decorator", "call"])),
        ("name", regex()),
        ("kind", enum_of(ENTRY_POINT_KINDS)),
        ("retryable", S::Bool.default(Value::Bool(false))),
    ])
    .check(Check::Refine(
        |r| {
            let o = r.as_object();
            let get = |k: &str| {
                o.and_then(|o| o.get(k))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            };
            get("pattern") == "call" || DECORATOR_LANGUAGES.contains(&get("language"))
        },
        "decorator entry points are read for typescript, javascript, python, java only",
        &["language"],
    ))
}

fn matcher_shape() -> Vec<(&'static str, S)> {
    vec![
        ("language", enum_of(LANGUAGES).optional()),
        ("pattern", regex().optional()),
        ("module", regex().optional()),
        ("member", regex().optional()),
    ]
}
fn has_matcher(m: &Value) -> bool {
    has(m, "pattern") || has(m, "module") || has(m, "member")
}
const MATCHER_HINT: &str = "set pattern, or module and/or member";

fn taint_rule() -> S {
    let mut sink = matcher_shape();
    sink.push(("arg", S::Int.check(Check::NumMin(0.0)).optional()));
    strict(vec![
        ("id", rule_id()),
        ("severity", sev_default("error")),
        ("title", str().min(1).optional()),
        (
            "sources",
            array(strict(matcher_shape()).refine(has_matcher, MATCHER_HINT))
                .default(Value::Array(vec![])),
        ),
        (
            "sinks",
            array(strict(sink).refine(has_matcher, MATCHER_HINT)).default(Value::Array(vec![])),
        ),
        (
            "sanitizers",
            array(strict(matcher_shape()).refine(has_matcher, MATCHER_HINT))
                .default(Value::Array(vec![])),
        ),
    ])
}

fn formula() -> S {
    S::Union(vec![
        str().min(1),
        strict(vec![("any", array(S::Lazy(formula)).min(1))]),
        strict(vec![(
            "all",
            array(S::Union(vec![
                S::Lazy(formula),
                strict(vec![("not", S::Lazy(formula))]),
            ]))
            .min(1),
        )]),
    ])
}

fn one_pattern(r: &Value) -> bool {
    ["pattern", "any", "all"]
        .iter()
        .filter(|k| has(r, k))
        .count()
        == 1
}
const ONE_PATTERN: &str = "set exactly one of pattern, any or all";

fn pattern_rule_shape(id: S) -> Vec<(&'static str, S)> {
    let metavar = || str().check(Check::Regex(metavar_ok, "a metavariable such as X or $X"));
    vec![
        ("id", id),
        ("language", enum_of(PATTERN_LANGUAGES)),
        ("severity", sev_default("warning")),
        ("message", str().min(1)),
        ("pattern", str().min(1).optional()),
        ("any", array(formula()).min(1).optional()),
        (
            "all",
            array(S::Union(vec![formula(), strict(vec![("not", formula())])]))
                .min(1)
                .optional(),
        ),
        ("inside", formula().optional()),
        ("notInside", formula().optional()),
        (
            "where",
            record(
                metavar(),
                strict(vec![
                    ("regex", case_regex().optional()),
                    ("type", case_regex().optional()),
                ])
                .refine(
                    |w| has(w, "regex") || has(w, "type"),
                    "set regex and/or type",
                ),
            )
            .default(Value::Object(Object::new())),
        ),
        ("redact", array(metavar()).default(Value::Array(vec![]))),
        ("confidence", probability().default(Value::Number(1.0))),
    ]
}

fn pattern_rule() -> S {
    strict(pattern_rule_shape(rule_id())).refine(one_pattern, ONE_PATTERN)
}

/// The built-in pack's rules: ids under builtin/.
pub fn builtin_pattern_rule() -> S {
    fn ok(s: &str) -> bool {
        s.strip_prefix("builtin/").is_some_and(|r| {
            !r.is_empty()
                && r.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
    }
    strict(pattern_rule_shape(str().check(Check::Regex(
        ok,
        "Invalid string: must match pattern /^builtin\\/[a-z0-9-]+$/",
    ))))
    .refine(one_pattern, ONE_PATTERN)
}

fn decision() -> S {
    let shape = strict(vec![
        ("enabled", S::Bool.default(Value::Bool(false))),
        (
            "endpoint",
            S::WithError(Box::new(str().check(Check::HttpUrl)), |_| {
                "endpoint must be an http(s) URL".into()
            })
            .optional(),
        ),
        ("model", str().min(1).optional()),
        ("confirmAbove", probability().default(Value::Number(0.7))),
        ("rejectBelow", probability().default(Value::Number(0.3))),
        ("concurrency", int_min1().default(Value::Number(4.0))),
        ("timeoutMs", int_min1().default(Value::Number(30_000.0))),
    ])
    .super_refine(|d, out| {
        let o = d.as_object().unwrap();
        if o.get("enabled") != Some(&Value::Bool(true)) {
            return;
        }
        if !o.contains_key("endpoint") {
            out.push(custom(
                &["endpoint"],
                "required when decision.enabled is true".into(),
            ));
        }
        if !o.contains_key("model") {
            out.push(custom(
                &["model"],
                "required when decision.enabled is true".into(),
            ));
        }
        let rb = o
            .get("rejectBelow")
            .and_then(Value::as_f64)
            .unwrap_or(f64::NAN);
        let ca = o
            .get("confirmAbove")
            .and_then(Value::as_f64)
            .unwrap_or(f64::NAN);
        if rb >= ca {
            out.push(custom(
                &["rejectBelow"],
                format!(
                    "must be below confirmAbove ({} >= {})",
                    js::number_to_string(rb),
                    js::number_to_string(ca)
                ),
            ));
        }
    });
    S::Pipe(Box::new(shape), |d| {
        let o = d.as_object().unwrap();
        if o.get("enabled") == Some(&Value::Bool(true)) {
            d
        } else {
            let mut off = Object::new();
            off.insert("enabled".into(), Value::Bool(false));
            Value::Object(off)
        }
    })
    .prefault(Value::Object(Object::new()))
}

fn lsp() -> S {
    let server = || strict(vec![("command", array(str().min(1)).min(1))]).optional();
    strict(vec![
        ("enabled", S::Bool.default(Value::Bool(false))),
        (
            "servers",
            strict(vec![
                ("python", server()),
                ("go", server()),
                ("java", server()),
                ("rust", server()),
                ("csharp", server()),
            ])
            .default(Value::Object(Object::new())),
        ),
        ("timeoutMs", int_min1().default(Value::Number(10_000.0))),
        ("concurrency", int_min1().default(Value::Number(4.0))),
    ])
}

fn empty_arr() -> Value {
    Value::Array(vec![])
}

fn rules_config_schema() -> S {
    let idem_default = {
        let mut o = Object::new();
        o.insert("enabled".into(), Value::Bool(true));
        o.insert("severity".into(), Value::str("error"));
        o.insert("extraGuards".into(), empty_arr());
        Value::Object(o)
    };
    let patterns = array(pattern_rule()).default(empty_arr()).refine(
        |rs| {
            let rs = rs.as_array().unwrap_or_default();
            let mut seen = std::collections::HashSet::new();
            rs.iter().all(|r| {
                let o = r.as_object();
                let get = |k: &str| {
                    o.and_then(|o| o.get(k))
                        .map(js::to_display)
                        .unwrap_or_else(|| "undefined".into())
                };
                seen.insert(format!("{}\0{}", get("id"), get("language")))
            })
        },
        "pattern rule ids must be unique per language",
    );
    let layer = vec![("name", str()), ("path", regex())];
    strict(vec![
        ("exclude", array(regex()).default(empty_arr())),
        ("forbidden", array(forbidden()).default(empty_arr())),
        (
            "noCircular",
            strict(vec![("severity", sev_default("warning"))])
                .nullable()
                .default(sev_obj("warning")),
        ),
        ("layers", array(strict(layer)).default(empty_arr())),
        ("layerSeverity", sev_default("error")),
        ("testFiles", regex().default(Value::str(DEFAULT_TEST_FILES))),
        (
            "exoticRequireStrings",
            array(str().min(1)).default(empty_arr()),
        ),
        ("entries", array(regex()).default(empty_arr())),
        ("unusedExport", toggle("warning")),
        ("unusedFile", toggle("warning")),
        ("unusedDependency", toggle("warning")),
        ("unusedClassMember", toggle("warning")),
        ("unusedEnumMember", toggle("warning")),
        ("allowed", array(allowed()).default(empty_arr())),
        ("allowedSeverity", sev_default("warning")),
        ("reachable", array(reachable()).default(empty_arr())),
        ("deprecated", toggle("warning")),
        ("undeclared", toggle("error")),
        ("devInProd", toggle("error")),
        ("typesMissing", toggle("note")),
        (
            "idempotency",
            strict(vec![
                ("enabled", S::Bool.default(Value::Bool(true))),
                ("severity", sev_default("error")),
                ("extraGuards", array(regex()).default(empty_arr())),
            ])
            .default(idem_default),
        ),
        ("decision", decision()),
        ("lsp", lsp().prefault(Value::Object(Object::new()))),
        ("effects", array(effect_rule()).default(empty_arr())),
        ("taint", array(taint_rule()).default(empty_arr())),
        ("taintEnabled", S::Bool.default(Value::Bool(true))),
        (
            "secrets",
            strict(vec![
                ("enabled", S::Bool.default(Value::Bool(true))),
                ("severity", sev_default("error")),
                ("allow", array(regex()).default(empty_arr())),
            ])
            .prefault(Value::Object(Object::new())),
        ),
        (
            "iac",
            strict(vec![("enabled", S::Bool.default(Value::Bool(true)))])
                .prefault(Value::Object(Object::new())),
        ),
        (
            "entryPoints",
            array(entry_point_rule()).default(empty_arr()),
        ),
        ("patterns", patterns),
        ("builtinPatterns", S::Bool.default(Value::Bool(true))),
        ("sharedDatabase", toggle("warning")),
        ("unownedService", toggle("warning")),
        ("deprecatedApi", toggle("warning")),
        ("unmatchedRoute", toggle("error")),
        ("orphanTopic", toggle("note")),
        ("openapiDrift", toggle("warning")),
        (
            "serviceBoundary",
            strict(vec![
                ("severity", sev_default("warning")),
                ("allow", array(regex()).default(empty_arr())),
            ])
            .nullable()
            .default(Value::Null),
        ),
    ])
}

/// The validated rules config: zod's output value.
#[derive(Clone, Debug)]
pub struct RulesConfig(pub Value);

impl RulesConfig {
    pub fn get(&self, key: &str) -> &Value {
        self.0
            .as_object()
            .and_then(|o| o.get(key))
            .unwrap_or(&Value::Null)
    }
    pub fn strings(&self, key: &str) -> Vec<String> {
        self.get(key)
            .as_array()
            .unwrap_or_default()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    }
}

/// Validates a parsed config document (null/undefined counts as {}).
pub fn validate_rules(raw: Option<Value>) -> Result<RulesConfig, String> {
    let raw = match raw {
        None | Some(Value::Null) => Value::Object(Object::new()),
        Some(v) => v,
    };
    zod::safe_parse(&rules_config_schema(), Some(raw))
        .map(RulesConfig)
        .map_err(|issues| {
            format!(
                "invalid {RULES_FILE}:\n{}",
                issues
                    .iter()
                    .map(Issue::line)
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        })
}

/// Loads <root>/.skim-rules.yaml; without the file, the defaults apply.
pub fn load_rules_config(root: &Path) -> Result<RulesConfig, String> {
    let path = root.join(RULES_FILE);
    let raw = if path.exists() {
        let text = crate::fsx::read_utf8(&path)?;
        Some(crate::yaml::parse(&text)?)
    } else {
        None
    };
    validate_rules(raw)
}

/// The workspace file schema (src/workspace/workspace.ts).
pub fn workspace_file_schema() -> S {
    strict(vec![
        (
            "projects",
            array(strict(vec![
                (
                    "name",
                    str().check(Check::Regex(
                        project_name_ok,
                        "use letters, digits, '.', '_' or '-', starting with a letter or digit",
                    )),
                ),
                ("path", str().min(1)),
            ]))
            .min(1),
        ),
        (
            "services",
            record(str(), array(str().min(1))).default(Value::Object(Object::new())),
        ),
    ])
    .super_refine(|w, out| {
        let mut seen = std::collections::HashSet::new();
        for (i, p) in w
            .as_object()
            .and_then(|o| o.get("projects"))
            .and_then(Value::as_array)
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            let name = p
                .as_object()
                .and_then(|o| o.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !seen.insert(name.clone()) {
                out.push(Issue {
                    path: vec![
                        Seg::Key("projects".into()),
                        Seg::Index(i),
                        Seg::Key("name".into()),
                    ],
                    code: "custom",
                    message: format!("duplicate project name \"{name}\""),
                    cont: Some(true),
                });
            }
        }
    })
}

#[allow(unused_imports)]
use object as _object;

#[cfg(test)]
mod tests;
