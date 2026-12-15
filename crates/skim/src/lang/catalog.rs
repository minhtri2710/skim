//! The effect and entry-point catalog shared by every language (src/lang/catalog.ts): custom rules from
//! .skim-rules.yaml first, then the built-in rules; the first match wins for effects.

use super::args::{Arg, Decorator};
use super::sql::{SinkMatch, classify_sql};
use crate::config::RulesConfig;
use crate::js::{self, Value};
use crate::jsre::JsRegex;
use crate::re;

/// A call as the matcher sees it, in any language.
pub struct CallView<'a> {
    pub language: &'a str,
    /// Called name: "post" for requests.post(...).
    pub callee: &'a str,
    /// Receiver text, or None for a plain call.
    pub receiver: Option<&'a str>,
    /// External module the receiver is bound to by an import or a declared/inferred type.
    pub receiver_module: Option<&'a str>,
    /// Declared or inferred type name of the receiver, when known.
    pub receiver_type: Option<&'a str>,
    /// External modules the file imports.
    pub modules: &'a [String],
    pub args: &'a [Arg],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum On {
    Function,
    Class,
    Call,
}

/// A decorator, annotation or registering call as the entry-point matcher sees it.
pub struct EntryView<'a> {
    pub language: &'a str,
    /// Name as written without "@".
    pub name: &'a str,
    pub args: &'a [Arg],
    pub modules: &'a [String],
    /// Decorators of the class that owns a decorated method (for class-level route prefixes).
    pub class_decorators: &'a [Decorator],
    /// Name of the decorated definition; "" for calls.
    pub target: &'a str,
    pub on: On,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EntryMatch {
    pub kind: String,
    pub retryable: bool,
    pub detail: String,
    /// For calls: index of the handler argument; negative counts from the end.
    pub handler: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pattern {
    Decorator,
    Call,
}

type EffectFn = Box<dyn Fn(&CallView) -> Option<Vec<SinkMatch>> + Send + Sync>;
type EntryFn = Box<dyn Fn(&EntryView) -> Vec<EntryMatch> + Send + Sync>;

pub struct EffectRule {
    languages: Vec<String>,
    member: JsRegex,
    /// An external module the file imports must match; with bound, the module the receiver is bound to.
    module: Option<JsRegex>,
    bound: bool,
    receiver: Option<JsRegex>,
    effect: EffectFn,
}

pub struct EntryRule {
    languages: Vec<String>,
    pattern: Pattern,
    name: JsRegex,
    module: Option<JsRegex>,
    entry: EntryFn,
}

pub struct Catalog {
    pub effects: Vec<EffectRule>,
    pub entries: Vec<EntryRule>,
}

/// Effects of a call by the first rule that matches it (several for a SQL text of several statements), or None.
pub fn match_effect(catalog: &Catalog, c: &CallView) -> Option<Vec<SinkMatch>> {
    for r in &catalog.effects {
        if !r.languages.iter().any(|l| l == c.language) || !r.member.test(c.callee) {
            continue;
        }
        if let Some(module) = &r.module {
            let modules: Vec<&str> = match c.receiver_module {
                Some(m) => vec![m],
                None if r.bound => vec![],
                None => c.modules.iter().map(String::as_str).collect(),
            };
            if !modules.iter().any(|m| module.test(m)) {
                continue;
            }
        }
        if let Some(recv) = &r.receiver {
            let by_text = c.receiver.is_some_and(|x| recv.test(x));
            let by_type = c
                .receiver_type
                .is_some_and(|t| !t.is_empty() && recv.test(t));
            if !by_text && !by_type {
                continue;
            }
        }
        if let Some(m) = (r.effect)(c) {
            return Some(m);
        }
    }
    None
}

pub fn match_entries(catalog: &Catalog, pattern: Pattern, v: &EntryView) -> Vec<EntryMatch> {
    for r in &catalog.entries {
        if r.pattern != pattern
            || !r.languages.iter().any(|l| l == v.language)
            || !r.name.test(v.name)
        {
            continue;
        }
        if let Some(module) = &r.module
            && !v.modules.iter().any(|m| module.test(m))
        {
            continue;
        }
        let out = (r.entry)(v);
        if !out.is_empty() {
            return out;
        }
    }
    Vec::new()
}

// ---------------------------------------------------------------- argument helpers

const MAX_TARGET: usize = 120;

fn flat(text: &str) -> String {
    let t = js::collapse_ws(text);
    if js::utf16_len(&t) > MAX_TARGET {
        format!("{}...", js::slice_utf16(&t, 0, MAX_TARGET))
    } else {
        t
    }
}

fn positional(args: &[Arg]) -> Vec<&Arg> {
    args.iter().filter(|a| a.name.is_none()).collect()
}

fn named<'a>(args: &'a [Arg], names: &[&str]) -> Option<&'a Arg> {
    args.iter()
        .find(|a| a.name.as_deref().is_some_and(|n| names.contains(&n)))
}

/// Display value of an argument: its static string, else its text.
pub fn arg_value(a: Option<&Arg>) -> String {
    match a {
        None => "?".into(),
        Some(a) => flat(a.str.as_deref().unwrap_or(&a.text)),
    }
}

/// Custom-rule target: the first positional argument, else the receiver.
fn default_target(c: &CallView) -> String {
    match positional(c.args).first() {
        Some(first) => arg_value(Some(first)),
        None => c.receiver.unwrap_or("?").to_string(),
    }
}

/// Effects of the SQL text of an argument; dynamic when it has no static part.
fn sql(a: Option<&Arg>) -> Vec<SinkMatch> {
    classify_sql(a.and_then(|a| a.pieces.as_deref()))
}

/// First positional argument with a static part (skips Go ctx and similar leading arguments).
fn first_string<'a>(c: &CallView<'a>) -> Option<&'a Arg> {
    c.args
        .iter()
        .filter(|a| a.name.is_none())
        .find(|a| a.pieces.is_some())
}

fn method_re() -> &'static JsRegex {
    re!(r"\b(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\b", "i")
}

fn method_in(text: &str) -> Option<String> {
    method_re().exec(text).and_then(|m| m.get(1))
}

/// An HTTP call as an effect (httpMatch of src/extract/catalog.ts).
pub fn http_match(method: Option<&str>, target: String) -> SinkMatch {
    match method {
        None => SinkMatch {
            kind: "http-out".into(),
            operation: "request".into(),
            idempotent: false,
            target,
            confidence: 0.6,
            columns: vec![],
        },
        Some(m) => {
            let m = js::to_lower(m);
            let idempotent = matches!(m.as_str(), "get" | "head" | "options" | "put" | "delete");
            SinkMatch {
                kind: "http-out".into(),
                operation: m,
                idempotent,
                target,
                confidence: 1.0,
                columns: vec![],
            }
        }
    }
}

/// An HTTP route as an entry point (routeEntry of src/extract/routes.ts): webhook when the path looks like one,
/// retryable when the sender of an unsafe method to a webhook path redelivers on failure.
pub fn route_entry(method: &str, path: &str) -> EntryMatch {
    let upper = js::to_upper(method);
    let webhook = re!("webhook|callback|hook", "i").test(path);
    EntryMatch {
        kind: if webhook { "webhook" } else { "http" }.into(),
        retryable: webhook && matches!(upper.as_str(), "POST" | "PUT" | "PATCH" | "DELETE" | "ALL"),
        detail: format!("{upper} {path}"),
        handler: None,
    }
}

// ---------------------------------------------------------------- effects

fn op(kind: &str, operation: &str, idempotent: bool, target: String) -> SinkMatch {
    SinkMatch {
        kind: kind.into(),
        operation: operation.into(),
        idempotent,
        target,
        confidence: 1.0,
        columns: vec![],
    }
}

fn one(m: SinkMatch) -> Option<Vec<SinkMatch>> {
    Some(vec![m])
}

fn py_http(c: &CallView) -> Option<Vec<SinkMatch>> {
    let pos = positional(c.args);
    if c.callee == "request" {
        let m = pos
            .first()
            .and_then(|a| a.str.clone())
            .or_else(|| named(c.args, &["method"]).and_then(|a| a.str.clone()));
        let url = pos.get(1).copied().or_else(|| named(c.args, &["url"]));
        return one(http_match(m.as_deref(), arg_value(url)));
    }
    one(http_match(
        Some(c.callee),
        arg_value(pos.first().copied().or_else(|| named(c.args, &["url"]))),
    ))
}

fn django(c: &CallView) -> Option<Vec<SinkMatch>> {
    let (kind, operation, idempotent) = match c.callee {
        "create" | "bulk_create" => ("db-write", "insert", false),
        "update" => ("db-write", "update", false),
        "update_or_create" | "get_or_create" => ("db-write", "upsert", true),
        "delete" => ("db-write", "delete", true),
        "get" | "filter" | "exclude" | "all" | "first" | "count" | "exists" => {
            ("db-read", "select", true)
        }
        _ => return None,
    };
    let receiver = c.receiver.unwrap_or("");
    if kind == "db-read" && !re!(r"\.objects$").test(receiver) {
        return None;
    }
    let model = re!(r"(\w+)\.objects\b")
        .exec(receiver)
        .and_then(|m| m.get(1))
        .unwrap_or_else(|| "?".into());
    one(op(kind, operation, idempotent, model))
}

/// Class name of an argument like Order(id=1), else its text.
fn model_of(a: Option<&Arg>) -> String {
    match a {
        None => "?".into(),
        Some(a) => re!(r"^([\w.]+)\(")
            .exec(&a.text)
            .and_then(|m| m.get(1))
            .unwrap_or_else(|| flat(&a.text)),
    }
}

fn sqlalchemy(c: &CallView) -> Option<Vec<SinkMatch>> {
    let a = positional(c.args).first().copied();
    match c.callee {
        "add" | "add_all" => one(op("db-write", "insert", false, model_of(a))),
        "merge" => one(op("db-write", "upsert", true, model_of(a))),
        "delete" => one(op("db-write", "delete", true, model_of(a))),
        "query" => one(op("db-read", "select", true, model_of(a))),
        "execute" => {
            let lead = |re: &JsRegex, a: &Arg| {
                re.exec(&a.text)
                    .and_then(|m| m.get(1))
                    .unwrap_or_else(|| "?".into())
            };
            if let Some(a) = a {
                if re!(r"^insert\(").test(&a.text) {
                    let upsert = re!(r#"\.on_conflict_do_(nothing|update)\(|\.prefix_with\(\s*["']OR (IGNORE|REPLACE)"#, "i").test(&a.text);
                    return one(op(
                        "db-write",
                        if upsert { "upsert" } else { "insert" },
                        upsert,
                        lead(re!(r"^insert\(\s*([\w.]+)"), a),
                    ));
                }
                if re!(r"^update\(").test(&a.text) {
                    return one(op(
                        "db-write",
                        "update",
                        false,
                        lead(re!(r"^update\(\s*([\w.]+)"), a),
                    ));
                }
                if re!(r"^delete\(").test(&a.text) {
                    return one(op(
                        "db-write",
                        "delete",
                        true,
                        lead(re!(r"^delete\(\s*([\w.]+)"), a),
                    ));
                }
                if re!(r"^select\(").test(&a.text) {
                    return one(op(
                        "db-read",
                        "select",
                        true,
                        lead(re!(r"^select\(\s*([\w.]+)"), a),
                    ));
                }
            }
            Some(sql(a))
        }
        _ => None,
    }
}

fn boto3(c: &CallView) -> Option<Vec<SinkMatch>> {
    let kw = |k: &str| arg_value(named(c.args, &[k]));
    let s3 = || format!("s3:{}/{}", kw("Bucket"), kw("Key"));
    let pos = positional(c.args);
    one(match c.callee {
        "send_message" | "send_message_batch" => op(
            "queue-publish",
            "publish",
            named(c.args, &["MessageDeduplicationId"]).is_some(),
            kw("QueueUrl"),
        ),
        "receive_message" => op("queue-consume", "receive", true, kw("QueueUrl")),
        "publish" | "publish_batch" => op("queue-publish", "publish", false, kw("TopicArn")),
        "put_object" | "copy_object" | "upload_file" | "upload_fileobj" => {
            let target = if c.callee.starts_with("upload") {
                format!(
                    "s3:{}/{}",
                    arg_value(pos.get(1).copied()),
                    arg_value(pos.get(2).copied())
                )
            } else {
                s3()
            };
            op("fs-write", "put", true, target)
        }
        "delete_object" | "delete_objects" => op("fs-write", "delete", true, s3()),
        "get_object" | "head_object" | "download_file" => op("fs-read", "get", true, s3()),
        "put_item" => op("db-write", "upsert", true, kw("TableName")),
        "update_item" => op("db-write", "update", false, kw("TableName")),
        "delete_item" => op("db-write", "delete", true, kw("TableName")),
        "get_item" | "query" | "scan" => op("db-read", "select", true, kw("TableName")),
        _ => return None,
    })
}

/// a.strings.join(",") || fallback
fn joined_or(a: Option<&Arg>, fallback: impl FnOnce() -> String) -> String {
    let j = a.map(|a| a.strings.join(",")).unwrap_or_default();
    if j.is_empty() { fallback() } else { j }
}

fn py_kafka(c: &CallView) -> Option<Vec<SinkMatch>> {
    let pos = positional(c.args);
    let first = pos.first().copied();
    if re!("^(send|send_and_wait|produce)$").test(c.callee) {
        return one(op(
            "queue-publish",
            "publish",
            false,
            arg_value(first.or_else(|| named(c.args, &["topic"]))),
        ));
    }
    if re!("^(KafkaConsumer|AIOKafkaConsumer)$").test(c.callee) {
        return one(op("queue-consume", "consume", true, arg_value(first)));
    }
    if c.callee == "subscribe" {
        return one(op(
            "queue-consume",
            "consume",
            true,
            joined_or(first, || arg_value(first)),
        ));
    }
    None
}

fn go_http(c: &CallView) -> Option<Vec<SinkMatch>> {
    if re!("^NewRequest(WithContext)?$").test(c.callee) {
        let pos = positional(c.args);
        let skip = if c.callee.ends_with("Context") { 1 } else { 0 };
        let m = pos.get(skip).copied();
        let url = pos.get(skip + 1).copied();
        let method = m
            .and_then(|m| m.str.clone())
            .or_else(|| method_in(&m.map(|m| m.text.clone()).unwrap_or_default()));
        return one(http_match(method.as_deref(), arg_value(url)));
    }
    let method = if c.callee == "PostForm" {
        "post".to_string()
    } else {
        js::to_lower(c.callee)
    };
    one(http_match(
        Some(&method),
        arg_value(positional(c.args).first().copied()),
    ))
}

fn go_kafka(c: &CallView) -> Option<Vec<SinkMatch>> {
    let topic = c
        .args
        .iter()
        .find_map(|a| a.keys.get("Topic").cloned())
        .unwrap_or_else(|| "?".into());
    let pos = positional(c.args);
    if re!("^(SendMessage|SendMessages|WriteMessages|Produce)$").test(c.callee) {
        return one(op("queue-publish", "publish", false, topic));
    }
    if re!("^(ReadMessage|FetchMessage|ConsumePartition)$").test(c.callee) {
        return one(op(
            "queue-consume",
            "consume",
            true,
            if c.callee == "ConsumePartition" {
                arg_value(pos.first().copied())
            } else {
                topic
            },
        ));
    }
    if c.callee == "Consume" {
        return one(op(
            "queue-consume",
            "consume",
            true,
            joined_or(pos.get(1).copied(), || "?".into()),
        ));
    }
    None
}

fn rest_template(c: &CallView) -> Option<Vec<SinkMatch>> {
    let pos = positional(c.args);
    let url = arg_value(pos.first().copied());
    if c.callee == "exchange" {
        return one(http_match(
            method_in(&pos.get(1).map(|a| a.text.clone()).unwrap_or_default()).as_deref(),
            url,
        ));
    }
    let m = re!("^(get|post|put|patch|delete)")
        .exec(c.callee)
        .and_then(|m| m.get(1))?;
    one(http_match(Some(&m), url))
}

fn rx(s: &str) -> JsRegex {
    JsRegex::new(s, "").unwrap()
}

fn effect_rule(
    langs: &[&str],
    module: Option<&str>,
    bound: bool,
    receiver: Option<JsRegex>,
    member: &str,
    effect: EffectFn,
) -> EffectRule {
    EffectRule {
        languages: langs.iter().map(|s| s.to_string()).collect(),
        member: rx(member),
        module: module.map(rx),
        bound,
        receiver,
        effect,
    }
}

const HTTP_VERBS: &str = "^(get|post|put|patch|delete|head|options|request)$";

fn builtin_effects() -> Vec<EffectRule> {
    let py = &["python"];
    let go = &["go"];
    let java = &["java"];
    vec![
        effect_rule(
            py,
            Some("^(requests|httpx)$"),
            true,
            None,
            HTTP_VERBS,
            Box::new(py_http),
        ),
        effect_rule(
            py,
            Some(r"^(requests|httpx|aiohttp)\b"),
            false,
            Some(JsRegex::new("(session|client)$", "i").unwrap()),
            HTTP_VERBS,
            Box::new(py_http),
        ),
        effect_rule(
            py,
            Some(r"^(sqlite3|psycopg2?|pymysql|MySQLdb|mysql\.connector|asyncpg|aiosqlite)\b"),
            false,
            None,
            "^(execute|executemany|executescript|fetch|fetchrow|fetchval)$",
            Box::new(|c| Some(sql(positional(c.args).first().copied()))),
        ),
        effect_rule(
            py,
            Some(r"^sqlalchemy\b"),
            false,
            Some(JsRegex::new("(session|db|conn|connection|engine)$", "i").unwrap()),
            "^(add|add_all|merge|delete|query|execute)$",
            Box::new(sqlalchemy),
        ),
        effect_rule(
            py,
            None,
            false,
            Some(rx(r"\w\.objects\b")),
            r"^\w+$",
            Box::new(django),
        ),
        effect_rule(
            py,
            Some(r"^(boto3|aioboto3|botocore)\b"),
            false,
            None,
            r"^\w+$",
            Box::new(boto3),
        ),
        effect_rule(
            py,
            Some(r"^(kafka|confluent_kafka|aiokafka)\b"),
            false,
            None,
            "^(send|send_and_wait|produce|subscribe|KafkaConsumer|AIOKafkaConsumer)$",
            Box::new(py_kafka),
        ),
        effect_rule(
            py,
            None,
            false,
            Some(rx(r"\w")),
            "^(delay|apply_async)$",
            Box::new(|c| {
                one(op(
                    "queue-publish",
                    "publish",
                    false,
                    format!("celery:{}", c.receiver.unwrap_or("null")),
                ))
            }),
        ),
        effect_rule(
            py,
            Some(r"^celery\b"),
            false,
            None,
            "^send_task$",
            Box::new(|c| {
                one(op(
                    "queue-publish",
                    "publish",
                    false,
                    format!("celery:{}", arg_value(positional(c.args).first().copied())),
                ))
            }),
        ),
        effect_rule(
            go,
            Some("^net\\/http$"),
            true,
            None,
            "^(Get|Head|Post|PostForm|NewRequest|NewRequestWithContext)$",
            Box::new(go_http),
        ),
        effect_rule(
            go,
            Some(r"^(database\/sql|github\.com\/jmoiron\/sqlx|github\.com\/jackc\/pgx)"),
            false,
            None,
            "^(Exec|Query|QueryRow|Get|Select)(Context)?$",
            Box::new(|c| Some(sql(first_string(c)))),
        ),
        effect_rule(
            go,
            Some(r"(IBM|Shopify)\/sarama|segmentio\/kafka-go|confluent-kafka-go"),
            false,
            None,
            "^(SendMessage|SendMessages|WriteMessages|Produce|ReadMessage|FetchMessage|ConsumePartition|Consume)$",
            Box::new(go_kafka),
        ),
        effect_rule(
            java,
            Some(r"^org\.springframework\.jdbc\b"),
            false,
            None,
            "^(update|batchUpdate|execute|query|queryForObject|queryForList|queryForMap|queryForRowSet)$",
            Box::new(|c| Some(sql(positional(c.args).first().copied()))),
        ),
        effect_rule(
            java,
            Some(r"^org\.springframework\.web\.client\b"),
            false,
            None,
            r"^(getFor\w+|postFor\w+|put|patchForObject|delete|exchange)$",
            Box::new(rest_template),
        ),
        effect_rule(
            java,
            Some(r"^org\.springframework\.web\.reactive\.function\.client\b"),
            false,
            None,
            "^(get|post|put|patch|delete)$",
            Box::new(|c| {
                if c.args.is_empty() {
                    one(http_match(Some(c.callee), "?".into()))
                } else {
                    None
                }
            }),
        ),
        effect_rule(
            java,
            Some(r"^org\.springframework\.kafka\b"),
            false,
            None,
            "^send$",
            Box::new(|c| {
                one(op(
                    "queue-publish",
                    "publish",
                    false,
                    arg_value(positional(c.args).first().copied()),
                ))
            }),
        ),
    ]
}

// ---------------------------------------------------------------- entry points

fn join_path(prefix: &str, path: &str) -> String {
    let parts: Vec<String> = [prefix, path]
        .iter()
        .map(|s| re!(r"^\/+|\/+$").replace_all(s, ""))
        .filter(|s| !s.is_empty())
        .collect();
    format!("/{}", parts.join("/"))
}

fn last_segment(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

fn py_route(v: &EntryView) -> Vec<EntryMatch> {
    let verb = last_segment(v.name);
    let path = positional(v.args)
        .first()
        .and_then(|a| a.str.clone())
        .or_else(|| named(v.args, &["path", "rule"]).and_then(|a| a.str.clone()));
    let Some(path) = path else { return vec![] };
    let methods: Vec<String> = if verb == "route" || verb == "api_route" {
        named(v.args, &["methods"])
            .map(|a| a.strings.clone())
            .unwrap_or_else(|| vec!["GET".into()])
    } else {
        vec![verb.to_string()]
    };
    let methods = if methods.is_empty() {
        vec!["GET".to_string()]
    } else {
        methods
    };
    methods.iter().map(|m| route_entry(m, &path)).collect()
}

/// Path of a Spring mapping annotation: its value/path, positional or keyed, first of an array.
fn spring_path(args: &[Arg]) -> String {
    let a = positional(args)
        .first()
        .copied()
        .or_else(|| named(args, &["value", "path"]));
    a.and_then(|a| a.str.clone().or_else(|| a.strings.first().cloned()))
        .unwrap_or_default()
}

fn spring_route(v: &EntryView) -> Vec<EntryMatch> {
    if v.on != On::Function {
        return vec![];
    }
    let prefix = v
        .class_decorators
        .iter()
        .find(|d| re!(r"(^|\.)RequestMapping$").test(&d.name));
    let path = join_path(
        &prefix.map(|p| spring_path(&p.args)).unwrap_or_default(),
        &spring_path(v.args),
    );
    let verb = re!(r"(\w+)Mapping$")
        .exec(v.name)
        .and_then(|m| m.get(1))
        .unwrap();
    let method = if verb == "Request" {
        method_in(
            &named(v.args, &["method"])
                .map(|a| a.text.clone())
                .unwrap_or_default(),
        )
        .unwrap_or_else(|| "ALL".into())
    } else {
        verb
    };
    vec![route_entry(&method, &path)]
}

fn listener(prefix: &'static str, keys: &'static [&'static str]) -> EntryFn {
    Box::new(move |v| {
        let a = named(v.args, keys).or_else(|| positional(v.args).first().copied());
        let names: Vec<String> = match a {
            Some(a) if !a.strings.is_empty() => a.strings.clone(),
            Some(a) => vec![a.text.clone()],
            None => vec!["?".into()],
        };
        vec![EntryMatch {
            kind: "queue".into(),
            retryable: true,
            detail: format!("{prefix}:{}", names.join(",")),
            handler: None,
        }]
    })
}

/// Go routes: "POST /path" patterns (Go 1.22 ServeMux) or a router method named after the verb.
fn go_route(v: &EntryView) -> Vec<EntryMatch> {
    let Some(pattern) = positional(v.args).first().and_then(|a| a.str.clone()) else {
        return vec![];
    };
    let verb = last_segment(v.name);
    let m = re!(r"^([A-Z]+)\s+(\S+)$").exec(&pattern);
    let mut e = if re!("^Handle(Func)?$").test(verb) {
        match m {
            Some(m) => route_entry(&m.get(1).unwrap(), &m.get(2).unwrap()),
            None => route_entry("ALL", &pattern),
        }
    } else {
        route_entry(if verb == "Any" { "ALL" } else { verb }, &pattern)
    };
    e.handler = Some(-1);
    vec![e]
}

/// Members a framework or the runtime calls by name; the unused-member rule never flags them.
pub const LIFECYCLE_MEMBERS: &[&str] = &[
    "ngOnInit",
    "ngOnChanges",
    "ngDoCheck",
    "ngAfterContentInit",
    "ngAfterContentChecked",
    "ngAfterViewInit",
    "ngAfterViewChecked",
    "ngOnDestroy",
    "render",
    "componentDidMount",
    "componentDidUpdate",
    "componentWillUnmount",
    "shouldComponentUpdate",
    "getSnapshotBeforeUpdate",
    "componentDidCatch",
    "getDerivedStateFromProps",
    "getDerivedStateFromError",
    "state",
    "defaultProps",
    "propTypes",
    "contextType",
    "displayName",
    "onModuleInit",
    "onModuleDestroy",
    "onApplicationBootstrap",
    "beforeApplicationShutdown",
    "onApplicationShutdown",
    "connectedCallback",
    "disconnectedCallback",
    "attributeChangedCallback",
    "adoptedCallback",
    "observedAttributes",
    "firstUpdated",
    "updated",
    "willUpdate",
    "shouldUpdate",
    "styles",
    "properties",
    "toString",
    "toJSON",
    "valueOf",
    "then",
    "main",
    "equals",
    "hashCode",
    "finalize",
    "readObject",
    "writeObject",
    "readResolve",
    "writeReplace",
    "readObjectNoData",
    "serialVersionUID",
    "close",
    "run",
    "call",
    "compareTo",
    "onCreate",
    "onStart",
    "onResume",
    "onPause",
    "onStop",
    "onDestroy",
    "onRestart",
    "onCreateView",
    "onViewCreated",
    "onDestroyView",
    "onSaveInstanceState",
    "Main",
    "ToString",
    "Equals",
    "GetHashCode",
    "Dispose",
    "DisposeAsync",
    "Finalize",
];

/// NestJS @Controller("orders") + @Post(":id") on a method.
fn nest_route(v: &EntryView) -> Vec<EntryMatch> {
    if v.on != On::Function {
        return vec![];
    }
    let prefix = match v.class_decorators.iter().find(|d| d.name == "Controller") {
        Some(c) => {
            let first = positional(&c.args).first().copied();
            first
                .and_then(|a| a.str.clone())
                .or_else(|| named(&c.args, &["path"]).and_then(|a| a.str.clone()))
                .or_else(|| first.and_then(|a| a.keys.get("path").cloned()))
                .unwrap_or_default()
        }
        None => String::new(),
    };
    let method = if v.name == "All" { "ALL" } else { v.name };
    let path = positional(v.args)
        .first()
        .and_then(|a| a.str.clone())
        .unwrap_or_default();
    vec![route_entry(method, &join_path(&prefix, &path))]
}

fn entry_rule(
    langs: &[&str],
    pattern: Pattern,
    name: &str,
    module: Option<&str>,
    entry: EntryFn,
) -> EntryRule {
    EntryRule {
        languages: langs.iter().map(|s| s.to_string()).collect(),
        pattern,
        name: rx(name),
        module: module.map(rx),
        entry,
    }
}

fn builtin_entries() -> Vec<EntryRule> {
    let tsjs = &["typescript", "javascript"];
    let py = &["python"];
    let go = &["go"];
    let java = &["java"];
    use Pattern::{Call, Decorator};
    vec![
        entry_rule(
            tsjs,
            Decorator,
            "^(Get|Post|Put|Patch|Delete|Head|Options|All)$",
            Some("^@nestjs\\/common$"),
            Box::new(nest_route),
        ),
        entry_rule(
            tsjs,
            Decorator,
            "^(MessagePattern|EventPattern)$",
            Some("^@nestjs\\/microservices$"),
            Box::new(|v| {
                vec![EntryMatch {
                    kind: "queue".into(),
                    retryable: true,
                    detail: format!("nest:{}", arg_value(positional(v.args).first().copied())),
                    handler: None,
                }]
            }),
        ),
        entry_rule(
            py,
            Decorator,
            r"^[\w.]+\.(route|api_route|get|post|put|patch|delete|head|options)$",
            Some(r"^(flask|fastapi|starlette|quart|sanic)\b"),
            Box::new(py_route),
        ),
        entry_rule(
            py,
            Decorator,
            r"^(shared_task|[\w.]+\.task)$",
            None,
            Box::new(|v| {
                vec![EntryMatch {
                    kind: "queue".into(),
                    retryable: true,
                    detail: format!("celery:{}", v.target),
                    handler: None,
                }]
            }),
        ),
        entry_rule(
            py,
            Call,
            "^(path|re_path|url)$",
            Some(r"^django\b"),
            Box::new(
                |v| match positional(v.args).first().and_then(|a| a.str.clone()) {
                    None => vec![],
                    Some(p) => {
                        let mut e = route_entry(
                            "ALL",
                            &join_path("", &re!(r"^\^|\$$").replace_all(&p, "")),
                        );
                        e.handler = Some(1);
                        vec![e]
                    }
                },
            ),
        ),
        entry_rule(
            go,
            Call,
            r"^([\w.]+\.)?(HandleFunc|Handle)$",
            Some(r"^(net\/http|github\.com\/gorilla\/mux)$"),
            Box::new(go_route),
        ),
        entry_rule(
            go,
            Call,
            r"^[\w.]+\.(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS|Any|Get|Post|Put|Patch|Delete|Head|Options)$",
            Some(r"gin-gonic\/gin|labstack\/echo|go-chi\/chi|gofiber\/fiber"),
            Box::new(go_route),
        ),
        entry_rule(
            java,
            Decorator,
            "^(Get|Post|Put|Patch|Delete|Request)Mapping$",
            Some(r"^org\.springframework\b"),
            Box::new(spring_route),
        ),
        entry_rule(
            java,
            Decorator,
            "^KafkaListener$",
            Some(r"^org\.springframework\.kafka\b"),
            listener("kafka", &["topics", "topicPattern"]),
        ),
        entry_rule(
            java,
            Decorator,
            "^RabbitListener$",
            Some(r"^org\.springframework\.amqp\b"),
            listener("amqp", &["queues"]),
        ),
    ]
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.as_object()
        .and_then(|o| o.get(k))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn bool_of(v: &Value, k: &str) -> bool {
    v.as_object().and_then(|o| o.get(k)) == Some(&Value::Bool(true))
}

/// The catalog for a rules config: custom effects and entry points first, then the built-ins.
pub fn compile_catalog(config: &RulesConfig) -> Catalog {
    let mut effects: Vec<EffectRule> = config
        .get("effects")
        .as_array()
        .unwrap_or(&[])
        .iter()
        .map(|r| {
            let (kind, operation, idempotent) = (
                str_of(r, "kind").to_string(),
                str_of(r, "operation").to_string(),
                bool_of(r, "idempotent"),
            );
            EffectRule {
                languages: vec![str_of(r, "language").to_string()],
                module: Some(rx(str_of(r, "module"))),
                member: rx(str_of(r, "member")),
                bound: false,
                receiver: None,
                effect: Box::new(move |c| {
                    one(op(&kind, &operation, idempotent, default_target(c)))
                }),
            }
        })
        .collect();
    effects.extend(builtin_effects());
    let mut entries: Vec<EntryRule> = config
        .get("entryPoints")
        .as_array()
        .unwrap_or(&[])
        .iter()
        .map(|r| {
            let (kind, retryable) = (str_of(r, "kind").to_string(), bool_of(r, "retryable"));
            EntryRule {
                languages: vec![str_of(r, "language").to_string()],
                pattern: if str_of(r, "pattern") == "call" {
                    Pattern::Call
                } else {
                    Pattern::Decorator
                },
                name: rx(str_of(r, "name")),
                module: None,
                entry: Box::new(move |v| {
                    let what = match positional(v.args).first() {
                        Some(first) => arg_value(Some(first)),
                        None => v.target.to_string(),
                    };
                    vec![EntryMatch {
                        kind: kind.clone(),
                        retryable,
                        detail: js::trim(&format!("{} {what}", v.name)).to_string(),
                        handler: Some(-1),
                    }]
                }),
            }
        })
        .collect();
    entries.extend(builtin_entries());
    Catalog { effects, entries }
}
