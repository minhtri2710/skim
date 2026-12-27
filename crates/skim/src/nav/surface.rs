//! The system surface: per service, the routes it serves (in code and declared), the routes and hosts it calls, the
//! topics it publishes and consumes, the tables it writes and reads and its other entry points, from indexed facts
//! only. A fact the index points to but could not resolve is listed as unknown, apart from what is absent.

use std::collections::BTreeMap;

use super::context::NavContext;
use super::files::{in_scope, normalize_scope};
use crate::error::Result;
use crate::link::services::service_of;
use crate::link::topics_of;
use crate::slice::target::{display_target, line_target};
use skim_core::js::{self, Value};
use skim_core::model::{EdgeFact, EffectFact, ServiceFact};
use skim_core::output::packet::{EvidenceSource, NextStep, Packet, STATIC_CAVEAT, Section, obj};

/// Most lines a section lists; the rest are counted.
pub const LISTED: usize = 20;

fn st(s: impl Into<String>) -> Value {
    Value::String(s.into())
}

fn num(n: usize) -> Value {
    Value::Number(n as f64)
}

fn file_of(id: &str) -> &str {
    &id[..id.find('#').unwrap_or(id.len())]
}

/// The first LISTED lines and a count of the rest.
pub fn capped(mut lines: Vec<String>, none: &str) -> Vec<String> {
    if lines.is_empty() {
        return vec![none.to_string()];
    }
    let more = lines.len().saturating_sub(LISTED);
    lines.truncate(LISTED);
    if more > 0 {
        lines.push(format!("{more} more not listed"));
    }
    lines
}

/// The first LISTED items as JSON and the total.
pub fn capped_data(items: Vec<Value>) -> Value {
    let total = items.len();
    obj(vec![
        ("total", num(total)),
        (
            "items",
            Value::Array(items.into_iter().take(LISTED).collect()),
        ),
    ])
}

/// True for an effect whose target the extractor could not read.
pub fn dynamic_target(e: &EffectFact) -> bool {
    e.target == "?" || e.operation == "dynamic"
}

/// The calls-route edge an http-out effect became, matched by symbol and call line.
pub fn route_call<'a>(edges: &'a [EdgeFact], e: &EffectFact) -> Vec<&'a EdgeFact> {
    edges
        .iter()
        .filter(|x| x.from_id == e.symbol_id && x.provenance.start_line == e.call_site.start_line)
        .collect()
}

/// "payments POST /payments" of a route key "route:payments POST /payments".
pub fn route_text(key: &str) -> &str {
    key.strip_prefix("route:").unwrap_or(key)
}

#[derive(Default)]
struct Served {
    method: String,
    path: String,
    handlers: Vec<String>,
    declared: Option<String>,
    deprecated: bool,
}

#[derive(Default)]
struct Svc {
    serves: BTreeMap<(String, String), Served>,
    entries: Vec<(String, String, String, bool)>,
    calls: Vec<(String, String, f64, String)>,
    unmatched: Vec<(String, String, String)>,
    publishes: BTreeMap<String, (Vec<String>, Vec<String>)>,
    consumes: BTreeMap<String, (Vec<String>, Vec<String>)>,
    tables: BTreeMap<String, (Vec<String>, usize)>,
    unknown: Vec<String>,
}

fn push_unique(v: &mut Vec<String>, s: String) {
    if !v.contains(&s) {
        v.push(s);
    }
}

pub fn surface(ctx: &NavContext, scope_text: &str) -> Result<Packet> {
    let scope = normalize_scope(scope_text);
    let store = ctx.store;
    let services: Vec<ServiceFact> = store.list_services()?;
    let mut by: BTreeMap<String, Svc> = BTreeMap::new();
    let mut evidence: Vec<EvidenceSource> = Vec::new();
    let mut seen = |p: &skim_core::model::Provenance| {
        evidence.push(EvidenceSource::new(&p.source, p.confidence));
    };
    let owner = |file: &str| -> Result<String> {
        Ok(service_of(&services, file)
            .map_err(crate::error::Error::Other)?
            .name
            .clone())
    };
    for r in store.list_routes()? {
        if !in_scope(&r.provenance.file, &scope) {
            continue;
        }
        seen(&r.provenance);
        let s = by.entry(r.service.clone()).or_default();
        let served = s
            .serves
            .entry((r.path.clone(), r.method.clone()))
            .or_insert_with(|| Served {
                method: r.method.clone(),
                path: r.path.clone(),
                ..Served::default()
            });
        if r.handler_id.is_empty() {
            served.declared = Some(line_target(
                &r.provenance.file,
                r.provenance.start_line,
                r.provenance.start_line,
            ));
            served.deprecated |= r.deprecated;
        } else {
            push_unique(&mut served.handlers, display_target(&r.handler_id));
        }
    }
    for e in store.list_entry_points()? {
        if e.kind == "http" || e.kind == "webhook" || !in_scope(&e.provenance.file, &scope) {
            continue;
        }
        seen(&e.provenance);
        by.entry(owner(&e.provenance.file)?)
            .or_default()
            .entries
            .push((
                e.kind.clone(),
                e.detail.clone(),
                display_target(&e.symbol_id),
                e.retryable,
            ));
    }
    let route_edges = store.list_edges(Some("calls-route"))?;
    let publish_edges = store.list_edges(Some("publishes-to"))?;
    for e in &route_edges {
        if !in_scope(&e.provenance.file, &scope) {
            continue;
        }
        seen(&e.provenance);
        by.entry(owner(&e.provenance.file)?)
            .or_default()
            .calls
            .push((
                display_target(&e.from_id),
                route_text(&e.to_id).to_string(),
                e.provenance.confidence,
                line_target(
                    &e.provenance.file,
                    e.provenance.start_line,
                    e.provenance.start_line,
                ),
            ));
    }
    let effects = store.list_effects()?;
    for e in &effects {
        let file = file_of(&e.symbol_id);
        if !in_scope(file, &scope) {
            continue;
        }
        seen(&e.provenance);
        let at = line_target(file, e.call_site.start_line, e.call_site.start_line);
        let from = display_target(&e.symbol_id);
        let s = by.entry(owner(file)?).or_default();
        match e.kind.as_str() {
            "http-out" if route_call(&route_edges, e).is_empty() => {
                s.unmatched
                    .push((from, format!("{} {}", e.operation, e.target), at))
            }
            "queue-publish" | "queue-consume" if dynamic_target(e) => s.unknown.push(format!(
                "{} with a topic not read from source at {at} ({from})",
                e.kind
            )),
            "queue-publish" => {
                for topic in topics_of(&e.target) {
                    let to: Vec<String> = publish_edges
                        .iter()
                        .filter(|x| x.from_id == e.symbol_id && x.provenance.detail == topic)
                        .map(|x| display_target(&x.to_id))
                        .collect();
                    let entry = s.publishes.entry(topic).or_default();
                    push_unique(&mut entry.0, from.clone());
                    for t in to {
                        push_unique(&mut entry.1, t);
                    }
                }
            }
            k if k.starts_with("db-") => {
                if dynamic_target(e) {
                    s.unknown.push(format!(
                        "{} {} with a table not read from source at {at} ({from})",
                        e.kind, e.operation
                    ));
                } else {
                    let t = s.tables.entry(e.target.clone()).or_default();
                    push_unique(&mut t.0, format!("{} {}", e.kind, e.operation));
                    t.1 += 1;
                }
            }
            _ => {}
        }
    }
    // consumers: queue entry points by topic, with the publishers linked to them
    for e in store.list_entry_points()? {
        if e.kind != "queue" || !in_scope(&e.provenance.file, &scope) {
            continue;
        }
        let consumer = display_target(&e.symbol_id);
        let s = by.entry(owner(&e.provenance.file)?).or_default();
        for topic in topics_of(&e.detail) {
            let from: Vec<String> = publish_edges
                .iter()
                .filter(|x| x.to_id == e.symbol_id && x.provenance.detail == topic)
                .map(|x| display_target(&x.from_id))
                .collect();
            let entry = s.consumes.entry(topic).or_default();
            push_unique(&mut entry.0, consumer.clone());
            for f in from {
                push_unique(&mut entry.1, f);
            }
        }
    }
    let mut sections: Vec<Section> = Vec::new();
    let mut data: Vec<Value> = Vec::new();
    for (name, s) in &mut by {
        let served: Vec<&Served> = s.serves.values().collect();
        for r in &served {
            if r.handlers.is_empty() {
                s.unknown.push(format!(
                    "{} {} declared at {} has no handler indexed",
                    r.method,
                    r.path,
                    r.declared.as_deref().unwrap_or("?")
                ));
            }
        }
        for (topic, (publishers, consumers)) in &s.publishes {
            if consumers.is_empty() {
                s.unknown.push(format!(
                    "topic {topic}: no consumer indexed (published by {})",
                    publishers.join(", ")
                ));
            }
        }
        for (topic, (consumers, publishers)) in &s.consumes {
            if publishers.is_empty() {
                s.unknown.push(format!(
                    "topic {topic}: no publisher indexed (consumed by {})",
                    consumers.join(", ")
                ));
            }
        }
        for (from, what, at) in &s.unmatched {
            s.unknown.push(format!(
                "http {what} at {at} ({from}): no indexed route matches"
            ));
        }
        let serve_lines: Vec<String> = served
            .iter()
            .map(|r| {
                let mut how = Vec::new();
                if !r.handlers.is_empty() {
                    how.push(format!("-> {}", r.handlers.join(", ")));
                }
                match &r.declared {
                    Some(d) => how.push(format!(
                        "declared at {d}{}",
                        if r.deprecated { ", deprecated" } else { "" }
                    )),
                    None => how.push("not declared in an API spec".into()),
                }
                format!("{} {}  {}", r.method, r.path, how.join("; "))
            })
            .collect();
        let call_lines: Vec<String> = s
            .calls
            .iter()
            .map(|(from, route, c, at)| {
                format!("{from} -> {route}  at {at} [{}]", js::number_to_string(*c))
            })
            .collect();
        let topic_lines: Vec<String> = s
            .publishes
            .iter()
            .map(|(t, (p, c))| {
                format!(
                    "publishes {t}  by {}{}",
                    p.join(", "),
                    if c.is_empty() {
                        String::new()
                    } else {
                        format!(" -> {}", c.join(", "))
                    }
                )
            })
            .chain(s.consumes.iter().map(|(t, (c, p))| {
                format!(
                    "consumes {t}  in {}{}",
                    c.join(", "),
                    if p.is_empty() {
                        String::new()
                    } else {
                        format!(" <- {}", p.join(", "))
                    }
                )
            }))
            .collect();
        let table_lines: Vec<String> = s
            .tables
            .iter()
            .map(|(t, (ops, n))| {
                format!(
                    "{t}  {} ({n} call site{})",
                    ops.join(", "),
                    if *n == 1 { "" } else { "s" }
                )
            })
            .collect();
        let entry_lines: Vec<String> = s
            .entries
            .iter()
            .map(|(k, d, t, r)| format!("{k} {d}{}  -> {t}", if *r { " (retryable)" } else { "" }))
            .collect();
        sections.push(Section {
            title: format!("{name}: serves ({})", served.len()),
            lines: capped(serve_lines, "no route indexed"),
            priority: 3,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        });
        sections.push(Section {
            title: format!("{name}: calls routes ({})", s.calls.len()),
            lines: capped(call_lines, "none indexed"),
            priority: 2,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        });
        sections.push(Section {
            title: format!("{name}: topics ({})", s.publishes.len() + s.consumes.len()),
            lines: capped(topic_lines, "none indexed"),
            priority: 1,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        });
        sections.push(Section {
            title: format!("{name}: tables ({})", s.tables.len()),
            lines: capped(table_lines, "none indexed"),
            priority: 1,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        });
        sections.push(Section {
            title: format!("{name}: other entry points ({})", s.entries.len()),
            lines: capped(entry_lines, "none indexed"),
            priority: 0,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        });
        sections.push(Section {
            title: format!("{name}: unknown ({})", s.unknown.len()),
            lines: capped(
                s.unknown.clone(),
                "none: every topic, route and service call above resolved",
            ),
            priority: 2,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        });
        data.push(obj(vec![
            ("service", st(name.clone())),
            (
                "serves",
                capped_data(
                    served
                        .iter()
                        .map(|r| {
                            obj(vec![
                                ("method", st(r.method.clone())),
                                ("path", st(r.path.clone())),
                                (
                                    "handlers",
                                    Value::Array(
                                        r.handlers.iter().map(|h| st(h.clone())).collect(),
                                    ),
                                ),
                                ("declaredAt", r.declared.clone().map_or(Value::Null, st)),
                                ("deprecated", Value::Bool(r.deprecated)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "callsRoutes",
                capped_data(
                    s.calls
                        .iter()
                        .map(|(f, r, c, at)| {
                            obj(vec![
                                ("from", st(f.clone())),
                                ("route", st(r.clone())),
                                ("confidence", Value::Number(*c)),
                                ("at", st(at.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "publishes",
                capped_data(
                    s.publishes
                        .iter()
                        .map(|(t, (p, c))| {
                            obj(vec![
                                ("topic", st(t.clone())),
                                (
                                    "publishers",
                                    Value::Array(p.iter().map(|x| st(x.clone())).collect()),
                                ),
                                (
                                    "consumers",
                                    Value::Array(c.iter().map(|x| st(x.clone())).collect()),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "consumes",
                capped_data(
                    s.consumes
                        .iter()
                        .map(|(t, (c, p))| {
                            obj(vec![
                                ("topic", st(t.clone())),
                                (
                                    "consumers",
                                    Value::Array(c.iter().map(|x| st(x.clone())).collect()),
                                ),
                                (
                                    "publishers",
                                    Value::Array(p.iter().map(|x| st(x.clone())).collect()),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "tables",
                capped_data(
                    s.tables
                        .iter()
                        .map(|(t, (ops, n))| {
                            obj(vec![
                                ("table", st(t.clone())),
                                (
                                    "operations",
                                    Value::Array(ops.iter().map(|x| st(x.clone())).collect()),
                                ),
                                ("callSites", num(*n)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "entryPoints",
                capped_data(
                    s.entries
                        .iter()
                        .map(|(k, d, t, r)| {
                            obj(vec![
                                ("kind", st(k.clone())),
                                ("detail", st(d.clone())),
                                ("target", st(t.clone())),
                                ("retryable", Value::Bool(*r)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "unknown",
                capped_data(s.unknown.iter().map(|u| st(u.clone())).collect()),
            ),
        ]));
    }
    let next: Vec<NextStep> = by
        .values()
        .flat_map(|s| s.serves.values().flat_map(|r| r.handlers.first().cloned()))
        .take(1)
        .map(|t| NextStep::new("contract", vec![("target", st(t))]))
        .collect();
    Ok(Packet {
        title: format!(
            "surface{}: {} service{}",
            if scope.is_empty() { String::new() } else { format!(" of {scope}") },
            by.len(),
            if by.len() == 1 { "" } else { "s" }
        ),
        sections: if sections.is_empty() {
            vec![Section::new("Services", vec![format!("no route, call, topic, table or entry point indexed{}", if scope.is_empty() { String::new() } else { format!(" under {scope}") })])]
        } else {
            sections
        },
        evidence,
        caveats: vec![
            STATIC_CAVEAT.into(),
            "unknown: a call, topic, route or table the index points to but could not resolve; \"none indexed\": nothing of that kind was found in the indexed files".into(),
        ],
        next,
        data: obj(vec![("scope", st(scope)), ("services", Value::Array(data))]),
    })
}
