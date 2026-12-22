//! Read rules into typed settings and serialize once, in the order used by the
//! rule engines and their index/cache salts.
mod architecture;
pub(crate) mod input;
mod patterns;
pub use architecture::{Allowed, Forbidden, From as RuleFrom, Reachable, Target as RuleTarget};
use input::Input;
pub(crate) use patterns::builtin_pattern;
pub use patterns::{Condition, Formula, Pattern};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::OnceLock;

use skim_core::js::{Object, Value};
use skim_core::jsre::JsRegex;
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
const DECORATOR_LANGUAGES: &[&str] = &["typescript", "javascript", "python", "java"];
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

/// Which files are tests, and by which rule.
pub struct TestFiles(JsRegex);

impl TestFiles {
    /// Why a logical path is a test file: "test file" (testFiles) or "go test file" (the Go toolchain builds a
    /// _test.go file only for tests); None for other files.
    pub fn why(&self, path: &str) -> Option<&'static str> {
        if path.ends_with("_test.go") {
            Some("go test file")
        } else if self.0.test(path) {
            Some("test file")
        } else {
            None
        }
    }
}

/// A regex of a pattern rule's where clause; a leading (?i) makes it case-insensitive.
pub(crate) fn where_regex(s: &str) -> Result<JsRegex, String> {
    match s.strip_prefix("(?i)") {
        Some(r) => JsRegex::new(r, "i"),
        None => JsRegex::new(s, ""),
    }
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

fn regex(i: &mut Input) -> String {
    let s = i.string();
    if !i.malformed && !JsRegex::is_valid(&s) {
        i.error("invalid regular expression")
    }
    s
}

fn rule_id(i: &mut Input) -> String {
    let s = i.string();
    if !i.malformed && !rule_id_ok(&s) {
        i.error("use lowercase letters, digits and '-'")
    }
    s
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    #[default]
    Warning,
    Note,
}
impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        }
    }
}
use Severity::{Error, Note, Warning};
fn severity(i: &mut Input, key: &'static str, default: Severity) -> Severity {
    i.optional(key, |i| i.variant(&["error", "warning", "note"]))
        .unwrap_or(default)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Toggle {
    pub severity: Severity,
}

fn toggle(i: &mut Input, key: &'static str, default: Severity) -> Option<Toggle> {
    i.optional(key, |i| {
        if i.value == Some(&Value::Null) {
            None
        } else {
            Some(i.object(|i| Toggle {
                severity: severity(i, "severity", default),
            }))
        }
    })
    .unwrap_or(Some(Toggle { severity: default }))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Layer {
    pub name: String,
    pub path: String,
}

/// Settings of skim radar (rules::radar): not a rule and not an index input, so absent from the document unless set.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Radar {
    pub min_group: u64,
    pub support: f64,
    pub expected: Vec<Expected>,
    pub change: ChangeRadar,
}

/// The checks of skim radar change (review::change_radar), by the names .skim-rules.yaml uses.
pub const CHANGE_CHECKS: [&str; 8] = [
    "change_shape",
    "unneeded_compat_shim",
    "gratuitous_schema_version_bump",
    "half_migrated_intermediate_state",
    "accommodation_layer_workaround",
    "unchosen_guarantee_bloat",
    "over_abstraction_ceremony",
    "silent_fallback_or_swallowed_error",
];

/// What the project says about itself to skim radar change.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ChangeRadar {
    /// prelaunch (no released consumer: compatibility paths serve nobody) or published (they may); None when unsaid.
    pub stage: Option<String>,
    /// The guarantees the project chose (GUARANTEES names); None when unsaid.
    pub guarantees: Option<Vec<String>>,
    pub expected: Vec<ChangeExpected>,
}

/// Guarantees whose machinery radar change recognizes by the words of new symbol names ("a b": word a then a word
/// starting with b).
pub const GUARANTEES: [(&str, &[&str]); 7] = [
    ("retry", &["retry", "retries", "backoff", "reattempt"]),
    (
        "cache",
        &["cache", "cached", "caching", "memo", "memoize", "lru"],
    ),
    ("queue", &["queue", "enqueue", "dequeue", "outbox"]),
    (
        "idempotency",
        &[
            "idempotent",
            "idempotency",
            "dedup",
            "dedupe",
            "deduplicate",
        ],
    ),
    ("lock", &["lock", "mutex", "semaphore", "lease"]),
    ("circuit-breaker", &["breaker", "circuit"]),
    (
        "rate-limit",
        &["throttle", "ratelimit", "ratelimiter", "rate limit"],
    ),
];

/// A change candidate the team intends: the check, a regex of its target, and why.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ChangeExpected {
    pub check: String,
    pub target: String,
    pub note: String,
}

fn change_radar(i: &mut Input) -> ChangeRadar {
    i.object(|i| ChangeRadar {
        stage: i.optional("stage", |i| i.choice(&["prelaunch", "published"])),
        guarantees: i.optional("guarantees", |i| {
            i.list(|i| i.choice(&GUARANTEES.map(|(g, _)| g)))
        }),
        expected: i
            .optional("expected", |i| {
                i.list(|i| {
                    i.object(|i| ChangeExpected {
                        check: i.field("check", |i| i.choice(&CHANGE_CHECKS)),
                        target: i.field("target", regex),
                        note: i.field("note", |i| i.text()),
                    })
                })
            })
            .unwrap_or_default(),
    })
}

/// A peer difference the team intends: a member (target regex) that lacks a feature (feature regex), and why.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Expected {
    pub target: String,
    pub missing: String,
    pub note: String,
}

fn radar(i: &mut Input) -> Radar {
    i.object(|i| Radar {
        min_group: i.optional("minGroup", |i| i.integer(3)).unwrap_or(5),
        support: i
            .optional("support", |i| {
                let p = i.probability();
                if !i.malformed && p <= 0.5 {
                    i.error("Too small: expected number to be >0.5")
                }
                p
            })
            .unwrap_or(0.8),
        expected: i
            .optional("expected", |i| {
                i.list(|i| {
                    i.object(|i| Expected {
                        target: i.field("target", regex),
                        missing: i.field("missing", regex),
                        note: i.field("note", |i| i.text()),
                    })
                })
            })
            .unwrap_or_default(),
        change: i.optional("change", change_radar).unwrap_or_default(),
    })
}

/// A domain term the project declares: a phrase people use for code, and the targets it stands for. Pure data: a lookup
/// whose query is the phrase (by key) reads the targets through the target resolver; nothing runs or is fetched.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Term {
    pub phrase: String,
    pub targets: Vec<String>,
    pub note: Option<String>,
}

impl Term {
    /// The words of the phrase, lowercased and without diacritics: a query names the term when its key is this key.
    pub fn key(&self) -> String {
        term_key(&self.phrase)
    }
}

/// The key of a phrase or query (Term::key): "Lãi suất", "lai-suat" and "laiSuat" have one key.
pub fn term_key(text: &str) -> String {
    crate::store::search::fold(&crate::store::search::words(text).join(" ")).into_owned()
}

fn terms(i: &mut Input) -> Vec<Term> {
    let list = i.list(|i| {
        i.object(|i| Term {
            phrase: i.field("phrase", |i| {
                let s = i.text();
                if !i.malformed && term_key(&s).is_empty() {
                    i.error("a phrase needs at least one word")
                } else if !i.malformed && s.contains(':') {
                    i.error("a phrase must not contain ':' (it would read as a target)")
                }
                s
            }),
            targets: i.field("targets", |i| i.nonempty_list(|i| i.text())),
            note: i.optional("note", |i| i.text()),
        })
    });
    if !i.malformed {
        for (n, t) in list.iter().enumerate() {
            if let Some(first) = list[..n].iter().position(|o| o.key() == t.key()) {
                i.at(
                    &n.to_string(),
                    format!(
                        "phrase \"{}\" has the key of terms.{first} \"{}\"",
                        t.phrase, list[first].phrase
                    ),
                );
            }
        }
    }
    list
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Idempotency {
    pub enabled: bool,
    pub severity: Severity,
    pub extra_guards: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Secrets {
    pub enabled: bool,
    pub severity: Severity,
    pub allow: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Iac {
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Boundary {
    pub severity: Severity,
    pub allow: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EffectKind {
    #[default]
    HttpOut,
    DbRead,
    DbWrite,
    QueuePublish,
    QueueConsume,
    FsWrite,
    FsRead,
    Process,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Effect {
    pub language: String,
    pub module: String,
    pub member: String,
    pub kind: EffectKind,
    pub operation: String,
    pub idempotent: bool,
}

fn effect(i: &mut Input) -> Effect {
    i.object(|i| Effect {
        language: i.field("language", |i| i.choice(LANGUAGES)),
        module: i.field("module", regex),
        member: i.field("member", regex),
        kind: i.field("kind", |i| {
            i.variant(&[
                "http-out",
                "db-read",
                "db-write",
                "queue-publish",
                "queue-consume",
                "fs-write",
                "fs-read",
                "process",
            ])
        }),
        operation: i.field("operation", |i| i.text()),
        idempotent: i.optional("idempotent", |i| i.boolean()).unwrap_or(false),
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    #[default]
    Http,
    Webhook,
    Queue,
    Cron,
    Cli,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryPattern {
    #[default]
    Decorator,
    Call,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct EntryPoint {
    pub language: String,
    pub pattern: EntryPattern,
    pub name: String,
    pub kind: EntryKind,
    pub retryable: bool,
}

fn entry_point(i: &mut Input) -> EntryPoint {
    let entry = i.object(|i| EntryPoint {
        language: i.field("language", |i| i.choice(LANGUAGES)),
        pattern: i.field("pattern", |i| i.variant(&["decorator", "call"])),
        name: i.field("name", regex),
        kind: i.field("kind", |i| {
            i.variant(&["http", "webhook", "queue", "cron", "cli"])
        }),
        retryable: i.optional("retryable", |i| i.boolean()).unwrap_or(false),
    });
    if !i.malformed
        && matches!(entry.pattern, EntryPattern::Decorator)
        && !DECORATOR_LANGUAGES.contains(&entry.language.as_str())
    {
        i.field("language", |i| {
            i.error("decorator entry points are read for typescript, javascript, python, java only")
        });
    }
    entry
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Matcher {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arg: Option<u64>,
}

fn matcher(i: &mut Input, sink: bool) -> Matcher {
    let m = i.object(|i| Matcher {
        language: i.optional("language", |i| i.choice(LANGUAGES)),
        pattern: i.optional("pattern", regex),
        module: i.optional("module", regex),
        member: i.optional("member", regex),
        arg: if sink {
            i.optional("arg", |i| i.integer(0))
        } else {
            None
        },
    });
    if !i.malformed && m.pattern.is_none() && m.module.is_none() && m.member.is_none() {
        i.error("set pattern, or module and/or member")
    }
    m
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Taint {
    pub id: String,
    pub severity: Severity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub sources: Vec<Matcher>,
    pub sinks: Vec<Matcher>,
    pub sanitizers: Vec<Matcher>,
}

fn taint(i: &mut Input) -> Taint {
    i.object(|i| Taint {
        id: i.field("id", rule_id),
        severity: severity(i, "severity", Error),
        title: i.optional("title", |i| i.text()),
        sources: i
            .optional("sources", |i| i.list(|i| matcher(i, false)))
            .unwrap_or_default(),
        sinks: i
            .optional("sinks", |i| i.list(|i| matcher(i, true)))
            .unwrap_or_default(),
        sanitizers: i
            .optional("sanitizers", |i| i.list(|i| matcher(i, false)))
            .unwrap_or_default(),
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Server {
    pub command: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Lsp {
    pub enabled: bool,
    #[serde(serialize_with = "ordered_map")]
    pub servers: Vec<(&'static str, Server)>,
    pub timeout_ms: u64,
    pub concurrency: u64,
}

fn lsp(i: &mut Input) -> Lsp {
    Lsp {
        enabled: i.optional("enabled", |i| i.boolean()).unwrap_or(false),
        servers: i
            .optional("servers", |i| {
                i.object(|i| {
                    ["python", "go", "java", "rust", "csharp"]
                        .into_iter()
                        .filter_map(|k| {
                            i.optional(k, |i| {
                                i.object(|i| Server {
                                    command: i.field("command", |i| i.nonempty_list(|i| i.text())),
                                })
                            })
                            .map(|s| (k, s))
                        })
                        .collect()
                })
            })
            .unwrap_or_default(),
        timeout_ms: i.optional("timeoutMs", |i| i.integer(1)).unwrap_or(10000),
        concurrency: i.optional("concurrency", |i| i.integer(1)).unwrap_or(4),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rules {
    pub exclude: Vec<String>,
    pub forbidden: Vec<Forbidden>,
    pub no_circular: Option<Toggle>,
    pub layers: Vec<Layer>,
    pub layer_severity: Severity,
    pub test_files: String,
    pub exotic_require_strings: Vec<String>,
    pub entries: Vec<String>,
    pub unused_export: Option<Toggle>,
    pub unused_file: Option<Toggle>,
    pub unused_dependency: Option<Toggle>,
    pub unused_class_member: Option<Toggle>,
    pub unused_enum_member: Option<Toggle>,
    pub allowed: Vec<Allowed>,
    pub allowed_severity: Severity,
    pub reachable: Vec<Reachable>,
    pub deprecated: Option<Toggle>,
    pub undeclared: Option<Toggle>,
    pub dev_in_prod: Option<Toggle>,
    pub types_missing: Option<Toggle>,
    pub idempotency: Idempotency,
    pub lsp: Lsp,
    pub effects: Vec<Effect>,
    pub taint: Vec<Taint>,
    pub taint_enabled: bool,
    pub secrets: Secrets,
    pub iac: Iac,
    pub entry_points: Vec<EntryPoint>,
    pub patterns: Vec<Pattern>,
    pub builtin_patterns: bool,
    pub shared_database: Option<Toggle>,
    pub unowned_service: Option<Toggle>,
    pub deprecated_api: Option<Toggle>,
    pub unmatched_route: Option<Toggle>,
    pub orphan_topic: Option<Toggle>,
    pub openapi_drift: Option<Toggle>,
    pub service_boundary: Option<Boundary>,
    #[serde(skip)]
    radar: Option<Radar>,
    #[serde(skip)]
    terms: Vec<Term>,
}

fn rules(i: &mut Input) -> Rules {
    i.object(|i| Rules {
        exclude: i.optional("exclude", |i| i.list(regex)).unwrap_or_default(),
        forbidden: i
            .optional("forbidden", |i| i.list(architecture::forbidden))
            .unwrap_or_default(),
        no_circular: toggle(i, "noCircular", Warning),
        layers: i
            .optional("layers", |i| {
                i.list(|i| {
                    i.object(|i| Layer {
                        name: i.field("name", |i| i.string()),
                        path: i.field("path", regex),
                    })
                })
            })
            .unwrap_or_default(),
        layer_severity: severity(i, "layerSeverity", Error),
        test_files: i
            .optional("testFiles", regex)
            .unwrap_or_else(|| DEFAULT_TEST_FILES.into()),
        exotic_require_strings: i
            .optional("exoticRequireStrings", |i| i.list(|i| i.text()))
            .unwrap_or_default(),
        entries: i.optional("entries", |i| i.list(regex)).unwrap_or_default(),
        unused_export: toggle(i, "unusedExport", Warning),
        unused_file: toggle(i, "unusedFile", Warning),
        unused_dependency: toggle(i, "unusedDependency", Warning),
        unused_class_member: toggle(i, "unusedClassMember", Warning),
        unused_enum_member: toggle(i, "unusedEnumMember", Warning),
        allowed: i
            .optional("allowed", |i| i.list(architecture::allowed))
            .unwrap_or_default(),
        allowed_severity: severity(i, "allowedSeverity", Warning),
        reachable: i
            .optional("reachable", |i| i.list(architecture::reachable))
            .unwrap_or_default(),
        deprecated: toggle(i, "deprecated", Warning),
        undeclared: toggle(i, "undeclared", Error),
        dev_in_prod: toggle(i, "devInProd", Error),
        types_missing: toggle(i, "typesMissing", Note),
        idempotency: i.field("idempotency", |i| {
            i.section(|i| Idempotency {
                enabled: i.optional("enabled", |i| i.boolean()).unwrap_or(true),
                severity: severity(i, "severity", Error),
                extra_guards: i
                    .optional("extraGuards", |i| i.list(regex))
                    .unwrap_or_default(),
            })
        }),
        lsp: i.field("lsp", |i| i.section(lsp)),
        effects: i
            .optional("effects", |i| i.list(effect))
            .unwrap_or_default(),
        taint: i.optional("taint", |i| i.list(taint)).unwrap_or_default(),
        taint_enabled: i.optional("taintEnabled", |i| i.boolean()).unwrap_or(true),
        secrets: i.field("secrets", |i| {
            i.section(|i| Secrets {
                enabled: i.optional("enabled", |i| i.boolean()).unwrap_or(true),
                severity: severity(i, "severity", Error),
                allow: i.optional("allow", |i| i.list(regex)).unwrap_or_default(),
            })
        }),
        iac: i.field("iac", |i| {
            i.section(|i| Iac {
                enabled: i.optional("enabled", |i| i.boolean()).unwrap_or(true),
            })
        }),
        entry_points: i
            .optional("entryPoints", |i| i.list(entry_point))
            .unwrap_or_default(),
        patterns: i
            .optional("patterns", patterns::patterns)
            .unwrap_or_default(),
        builtin_patterns: i
            .optional("builtinPatterns", |i| i.boolean())
            .unwrap_or(true),
        shared_database: toggle(i, "sharedDatabase", Warning),
        unowned_service: toggle(i, "unownedService", Warning),
        deprecated_api: toggle(i, "deprecatedApi", Warning),
        unmatched_route: toggle(i, "unmatchedRoute", Error),
        orphan_topic: toggle(i, "orphanTopic", Note),
        openapi_drift: toggle(i, "openapiDrift", Warning),
        service_boundary: i
            .optional("serviceBoundary", |i| {
                if i.value == Some(&Value::Null) {
                    None
                } else {
                    Some(i.object(|i| Boundary {
                        severity: severity(i, "severity", Warning),
                        allow: i.optional("allow", |i| i.list(regex)).unwrap_or_default(),
                    }))
                }
            })
            .flatten(),
        radar: i.optional("radar", radar),
        terms: i.optional("terms", terms).unwrap_or_default(),
    })
}

fn ordered_map<S: serde::Serializer, K: Serialize, V: Serialize>(
    entries: &[(K, V)],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(entries.iter().map(|(k, v)| (k, v)))
}

fn document(data: impl Serialize) -> Value {
    serde_json::to_value(data)
        .expect("serializable validated configuration")
        .into()
}

/// Canonical, validated input to the rule engines and index salts.
#[derive(Clone, Debug)]
pub struct RulesConfig {
    /// Typed validated rule settings (private so the lazy document cache can never drift).
    rules: Rules,
    /// Lazily materialized canonical JS Value for legacy callers that still read by string key.
    document: OnceLock<Value>,
    /// radar settings; the defaults when .skim-rules.yaml has no radar key.
    pub radar: Radar,
    /// Declared domain terms, in file order; not an index input.
    pub terms: Vec<Term>,
}
impl RulesConfig {
    /// Read-only access to the typed validated rule settings.
    pub fn rules(&self) -> &Rules {
        &self.rules
    }
    /// Lazily materialized canonical document Value (only built on demand).
    pub(crate) fn document(&self) -> &Value {
        self.document.get_or_init(|| document(&self.rules))
    }
    /// Canonical JSON representation of the validated rule settings (excluding radar and terms).
    pub fn to_canonical_json(&self) -> String {
        self.document().to_json()
    }
    pub(crate) fn get(&self, key: &str) -> &Value {
        self.document()
            .as_object()
            .and_then(|o| o.get(key))
            .unwrap_or(&Value::Null)
    }
    /// The regex of test files (testFiles).
    pub fn test_files(&self) -> String {
        self.rules.test_files.clone()
    }
    /// The test files of the workspace: testFiles, and Go's _test.go files whatever testFiles says.
    pub fn tests(&self) -> TestFiles {
        TestFiles(JsRegex::new(&self.rules.test_files, "").expect("validated regex"))
    }
    /// Typed string-list lookup without serializing to Value.
    pub(crate) fn strings(&self, key: &str) -> Vec<String> {
        match key {
            "exclude" => self.rules.exclude.clone(),
            "exoticRequireStrings" => self.rules.exotic_require_strings.clone(),
            "entries" => self.rules.entries.clone(),
            _ => Vec::new(),
        }
    }
}

fn validate_rules(raw: Option<Value>) -> Result<RulesConfig, String> {
    let raw = raw
        .filter(|v| *v != Value::Null)
        .unwrap_or_else(|| Value::Object(Object::new()));
    let mut data =
        Input::read(&raw, rules).map_err(|errors| input::diagnostic(RULES_FILE, errors))?;
    let terms = std::mem::take(&mut data.terms);
    let radar = data.radar.take().unwrap_or(Radar {
        min_group: 5,
        support: 0.8,
        expected: Vec::new(),
        change: ChangeRadar::default(),
    });
    Ok(RulesConfig {
        rules: data,
        document: OnceLock::new(),
        terms,
        radar,
    })
}

/// Loads <root>/.skim-rules.yaml; without the file, the defaults apply.
pub fn load_rules_config(root: &Path) -> Result<RulesConfig, String> {
    let path = root.join(RULES_FILE);
    let raw = if path.exists() {
        let text = crate::fsx::read_utf8(&path)?;
        Some(skim_core::yaml::parse(&text)?)
    } else {
        None
    };
    validate_rules(raw)
}

#[cfg(test)]
mod tests;
