//! Cross-service governance over the linked workspace (src/rules/services.ts): shared-database, unowned-service,
//! deprecated-api, unmatched-route-call, orphan-topic, openapi-drift and service-boundary.

use std::collections::{BTreeMap, HashSet};

use super::imports::import_edges;
use super::owners::Owners;
use super::packages::import_evidence;
use super::unused::toggle;
use crate::config::RulesConfig;
use crate::link::services::service_of;
use crate::link::urls::match_path;
use crate::link::{HostMatch, consumers_by_topic, http_calls, match_routes, topics_of};
use crate::store::Store;
use crate::workspace::Workspace;
use skim_core::js::{self, Object, Value};
use skim_core::jsre::JsRegex;
use skim_core::model::{FindingFact, Location, MODULE_NAME, RouteFact, finding_id, route_key};

fn se(e: impl ToString) -> String {
    e.to_string()
}

fn obj(fields: Vec<(&str, Value)>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<Object>(),
    )
}

fn num(n: i64) -> Value {
    Value::Number(n as f64)
}

fn file_of(symbol_id: &str) -> &str {
    &symbol_id[..symbol_id.find('#').unwrap_or(0)]
}

fn same_method(a: &RouteFact, b: &RouteFact) -> bool {
    a.method == b.method || a.method == "ALL" || b.method == "ALL"
}

/// Whether the code route serves every request the declared one describes: its template matches the declared path
/// (a code parameter serves a declared literal).
fn serves(code: &RouteFact, declared: &RouteFact) -> bool {
    same_method(code, declared) && match_path(&code.path, &declared.path) >= 0
}

/// Near matches that do not prove a route is implemented or declared: the code path is the declared one without a
/// leading prefix (a router mounted under a prefix skim does not resolve), or a declared parameter the code serves
/// only for one literal value.
fn nearly(code: &RouteFact, declared: &RouteFact) -> Option<&'static str> {
    if !same_method(code, declared) {
        return None;
    }
    let c: Vec<&str> = code.path.split('/').filter(|s| !s.is_empty()).collect();
    let d: Vec<&str> = declared.path.split('/').filter(|s| !s.is_empty()).collect();
    if c.len() < d.len()
        && !c.is_empty()
        && match_path(
            &format!("/{}", c.join("/")),
            &format!("/{}", d[d.len() - c.len()..].join("/")),
        ) >= 0
    {
        return Some("prefix");
    }
    if c.len() == d.len() && match_path(&declared.path, &code.path) >= 0 {
        return Some("literal");
    }
    None
}

fn at(r: &RouteFact) -> String {
    format!("{}:{}", r.provenance.file, r.provenance.start_line)
}

#[allow(clippy::too_many_arguments)]
fn push_drift(
    out: &mut Vec<FindingFact>,
    service: &str,
    severity: &str,
    r: &RouteFact,
    side: &str,
    candidates: &[&RouteFact],
    why: Option<&str>,
) {
    let loc = Location {
        file: r.provenance.file.clone(),
        start_line: r.provenance.start_line,
        end_line: r.provenance.start_line,
    };
    let what = format!("{} {} of {service}", r.method, r.path);
    let base = if side == "declared" {
        format!("{what} is declared in the API document but no code route serves it")
    } else {
        format!("{what} is served in code but no API document of the service declares it")
    };
    let near: Vec<String> = candidates
        .iter()
        .map(|c| format!("{} {} ({})", c.method, c.path, at(c)))
        .collect();
    let reason = if why == Some("prefix") {
        "the paths differ only by a leading prefix a router mount may add"
    } else {
        "the code serves one literal value of the declared parameter"
    };
    let mut route = vec![
        ("method", Value::str(r.method.clone())),
        ("urlPath", Value::str(r.path.clone())),
        ("at", Value::str(at(r))),
    ];
    if !r.api.is_empty() {
        route.push(("api", Value::str(r.api.clone())));
    }
    out.push(FindingFact {
        id: finding_id(
            "openapi-drift",
            &loc,
            &[route_key(&r.service, &r.method, &r.path), side.to_string()],
        ),
        rule_id: "openapi-drift".into(),
        severity: if why.is_none() {
            severity.to_string()
        } else {
            "note".into()
        },
        message: if why.is_none() {
            base
        } else {
            format!(
                "{base} exactly; nearest: {}, uncertain because {reason}",
                near.join(", ")
            )
        },
        location: loc,
        evidence: obj(vec![
            ("service", Value::str(service)),
            ("side", Value::str(side)),
            ("route", obj(route)),
            ("ambiguous", Value::Bool(why.is_some())),
            (
                "candidates",
                Value::Array(
                    candidates
                        .iter()
                        .map(|c| {
                            obj(vec![
                                ("method", Value::str(c.method.clone())),
                                ("urlPath", Value::str(c.path.clone())),
                                ("at", Value::str(at(c))),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "provenance",
                obj(vec![
                    ("source", Value::str(r.provenance.source.clone())),
                    (
                        "confidence",
                        Value::Number(if why.is_none() { 1.0 } else { 0.5 }),
                    ),
                ]),
            ),
        ]),
    });
}

/// OpenAPI contract drift per service that both declares routes (OpenAPI documents, API entities) and serves routes
/// in code: a declared operation no code route serves, and a code route no declared operation describes. A near match
/// is reported as a note naming the candidate, never as a violation. Drift is compared only when code serves at least
/// one declared operation exactly: without that overlap one note says the evidence more likely misses the framework or
/// the mount prefix.
fn openapi_drift(routes: &[RouteFact], severity: &str) -> Vec<FindingFact> {
    let mut out = Vec::new();
    let mut services: Vec<String> = routes
        .iter()
        .map(|r| r.service.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    js::sort_strings(&mut services);
    for service in services {
        let own: Vec<&RouteFact> = routes.iter().filter(|r| r.service == service).collect();
        let declared: Vec<&RouteFact> = own
            .iter()
            .copied()
            .filter(|r| r.handler_id.is_empty())
            .collect();
        let code: Vec<&RouteFact> = own
            .iter()
            .copied()
            .filter(|r| !r.handler_id.is_empty())
            .collect();
        if declared.is_empty() || code.is_empty() {
            continue;
        }
        if !declared.iter().any(|d| code.iter().any(|c| serves(c, d))) {
            let first = declared[0];
            let loc = Location {
                file: first.provenance.file.clone(),
                start_line: first.provenance.start_line,
                end_line: first.provenance.start_line,
            };
            out.push(FindingFact {
                id: finding_id("openapi-drift", &loc, &[format!("service:{service}"), "no-overlap".into()]),
                rule_id: "openapi-drift".into(),
                severity: "note".into(),
                message: format!("the {} declared operation(s) and {} code route(s) of {service} share none, so drift is not compared: skim may not read the framework serving them, or a mount prefix differs", declared.len(), code.len()),
                location: loc,
                evidence: obj(vec![
                    ("service", Value::str(service.clone())),
                    ("side", Value::str("none")),
                    ("declared", num(declared.len() as i64)),
                    ("implemented", num(code.len() as i64)),
                    ("ambiguous", Value::Bool(true)),
                    ("candidates", Value::Array(vec![])),
                    ("provenance", obj(vec![("source", Value::str(first.provenance.source.clone())), ("confidence", Value::Number(0.5))])),
                ]),
            });
            continue;
        }
        for d in &declared {
            if code.iter().any(|c| serves(c, d)) {
                continue;
            }
            let near: Vec<&RouteFact> = code
                .iter()
                .copied()
                .filter(|c| nearly(c, d).is_some())
                .collect();
            let why = near.first().and_then(|n| nearly(n, d));
            push_drift(&mut out, &service, severity, d, "declared", &near, why);
        }
        let mut keys: HashSet<String> = HashSet::new();
        for c in &code {
            // one finding per served route, however many handlers register it
            let key = route_key(&c.service, &c.method, &c.path);
            if keys.contains(&key)
                || declared.iter().any(|d| {
                    same_method(c, d)
                        && (match_path(&c.path, &d.path) >= 0 || match_path(&d.path, &c.path) >= 0)
                })
            {
                continue;
            }
            keys.insert(key);
            let near: Vec<&RouteFact> = declared
                .iter()
                .copied()
                .filter(|d| nearly(c, d).is_some())
                .collect();
            let why = near.first().and_then(|n| nearly(c, n));
            push_drift(&mut out, &service, severity, c, "implemented", &near, why);
        }
    }
    out
}

/// Imports of a file another service owns: one service reaching into another's code instead of its API. Targets
/// matching an allow regex (a shared library) are permitted.
fn boundary_findings(
    store: &Store,
    services: &[skim_core::model::ServiceFact],
    severity: &str,
    allow: &[String],
) -> Result<Vec<FindingFact>, String> {
    if services.len() < 2 {
        return Ok(Vec::new());
    }
    let allow: Vec<JsRegex> = allow
        .iter()
        .map(|a| JsRegex::new(a, ""))
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for e in import_edges(&store.import_facts().map_err(se)?) {
        let Some(to_file) = e.to_file.as_deref() else {
            continue;
        };
        if allow.iter().any(|a| a.test(to_file)) {
            continue;
        }
        let from = service_of(services, &e.from)?.name.clone();
        let to = service_of(services, to_file)?.name.clone();
        if from == to {
            continue;
        }
        let loc = e.location();
        out.push(FindingFact {
            id: finding_id(
                "service-boundary",
                &loc,
                &[
                    format!("{}#{MODULE_NAME}", e.from),
                    format!("{to_file}#{MODULE_NAME}"),
                ],
            ),
            rule_id: "service-boundary".into(),
            severity: severity.into(),
            message: format!(
                "{} (service {from}) imports {to_file} of service {to}",
                e.from
            ),
            location: loc,
            evidence: obj(vec![
                ("fromService", Value::str(from)),
                ("toService", Value::str(to)),
                ("import", import_evidence(&e)),
            ]),
        });
    }
    Ok(out)
}

fn host_name(h: HostMatch) -> &'static str {
    match h {
        HostMatch::Wildcard => "wildcard",
        HostMatch::Configured => "configured",
        HostMatch::Named => "named",
        HostMatch::Internal => "internal",
        HostMatch::External => "external",
    }
}

struct Site {
    file: String,
    line: i64,
    symbol_id: String,
}

/// Cross-service governance over the linked workspace: shared-database (a table written by two services),
/// unowned-service (no CODEOWNERS entry covers any of its files and its catalog-info.yaml Component names no owner,
/// when the repository has CODEOWNERS), deprecated-api (a call to a route its OpenAPI document marks deprecated),
/// unmatched-route-call (a call to a known service that serves no route matching it), orphan-topic (published and never
/// consumed in a workspace of several services, or the reverse), openapi-drift and, when configured, service-boundary.
pub fn service_findings(
    ws: &Workspace,
    store: &Store,
    config: &RulesConfig,
) -> Result<Vec<FindingFact>, String> {
    let services = store.list_services().map_err(se)?;
    if services.is_empty() {
        return Ok(Vec::new());
    }
    let mut out: Vec<FindingFact> = Vec::new();
    let svc =
        |file: &str| -> Result<String, String> { Ok(service_of(&services, file)?.name.clone()) };

    if let Some(severity) = toggle(config, "sharedDatabase") {
        let mut writers: BTreeMap<String, BTreeMap<String, Site>> = BTreeMap::new();
        for e in store.list_effects().map_err(se)? {
            if e.kind != "db-write" || e.target == "?" || skim_core::re!(r"\s").test(&e.target) {
                continue;
            }
            let table = js::to_lower(&e.target);
            let s = svc(file_of(&e.symbol_id))?;
            let by_service = writers.entry(table).or_default();
            by_service.entry(s).or_insert(Site {
                file: file_of(&e.symbol_id).to_string(),
                line: e.call_site.start_line,
                symbol_id: e.symbol_id.clone(),
            });
        }
        let mut tables: Vec<(&String, &BTreeMap<String, Site>)> = writers.iter().collect();
        tables.sort_by(|a, b| js::cmp_utf16(a.0, b.0));
        for (table, by_service) in tables {
            if by_service.len() < 2 {
                continue;
            }
            let mut sites: Vec<(&String, &Site)> = by_service.iter().collect();
            sites.sort_by(|a, b| js::cmp_utf16(a.0, b.0));
            let first = sites[0].1;
            let location = Location {
                file: first.file.clone(),
                start_line: first.line,
                end_line: first.line,
            };
            let ids: Vec<String> = sites.iter().map(|(_, w)| w.symbol_id.clone()).collect();
            out.push(FindingFact {
                id: finding_id("shared-database", &location, &ids),
                rule_id: "shared-database".into(),
                severity: severity.clone(),
                message: format!(
                    "table {table} is written by {} services: {}",
                    sites.len(),
                    sites
                        .iter()
                        .map(|(s, w)| format!("{s} ({}:{})", w.file, w.line))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                location,
                evidence: obj(vec![
                    ("table", Value::str(table.clone())),
                    (
                        "writers",
                        Value::Array(
                            sites
                                .iter()
                                .map(|(s, w)| {
                                    obj(vec![
                                        ("service", Value::str((*s).clone())),
                                        ("file", Value::str(w.file.clone())),
                                        ("line", num(w.line)),
                                        ("symbol", Value::str(w.symbol_id.clone())),
                                    ])
                                })
                                .collect(),
                        ),
                    ),
                ]),
            });
        }
    }

    if let Some(severity) = toggle(config, "unownedService") {
        let owners = Owners::new(ws)?;
        if owners.has_codeowners() {
            let mut files: Vec<String> = Vec::new();
            for f in store.list_files().map_err(se)? {
                files.push(f.path);
            }
            for s in &services {
                let mut own: Vec<&String> = Vec::new();
                for f in &files {
                    if svc(f)? == s.name {
                        own.push(f);
                    }
                }
                if own.is_empty() || s.component.as_ref().is_some_and(|c| !c.owner.is_empty()) {
                    continue;
                }
                let mut declared = false;
                for f in &own {
                    if owners.declared(f)?.is_some() {
                        declared = true;
                        break;
                    }
                }
                if declared {
                    continue;
                }
                let location = Location {
                    file: if s.manifest.is_empty() {
                        own[0].clone()
                    } else {
                        s.manifest.clone()
                    },
                    start_line: 1,
                    end_line: 1,
                };
                out.push(FindingFact {
                    id: finding_id("unowned-service", &location, std::slice::from_ref(&s.name)),
                    rule_id: "unowned-service".into(),
                    severity: severity.clone(),
                    message: format!("service {} ({}) has no CODEOWNERS entry for any of its {} files and no catalog-info.yaml owner", s.name, if s.dir.is_empty() { "workspace root" } else { &s.dir }, own.len()),
                    location,
                    evidence: obj(vec![("service", Value::str(s.name.clone())), ("dir", Value::str(s.dir.clone())), ("files", num(own.len() as i64))]),
                });
            }
        }
    }

    let routes = store.list_routes().map_err(se)?;
    if let Some(severity) = toggle(config, "deprecatedApi") {
        let deprecated: std::collections::HashMap<String, &RouteFact> = routes
            .iter()
            .filter(|r| r.deprecated)
            .map(|r| (route_key(&r.service, &r.method, &r.path), r))
            .collect();
        for e in store.list_edges(Some("calls-route")).map_err(se)? {
            let Some(r) = deprecated.get(&e.to_id) else {
                continue;
            };
            let location = Location {
                file: e.provenance.file.clone(),
                start_line: e.provenance.start_line,
                end_line: e.provenance.end_line,
            };
            out.push(FindingFact {
                id: finding_id(
                    "deprecated-api",
                    &location,
                    &[e.from_id.clone(), e.to_id.clone()],
                ),
                rule_id: "deprecated-api".into(),
                severity: severity.clone(),
                message: format!(
                    "calls {} {} of {}, deprecated in {}:{}",
                    r.method, r.path, r.service, r.provenance.file, r.provenance.start_line
                ),
                location,
                evidence: obj(vec![
                    ("caller", Value::str(e.from_id.clone())),
                    (
                        "route",
                        obj(vec![
                            ("service", Value::str(r.service.clone())),
                            ("method", Value::str(r.method.clone())),
                            ("urlPath", Value::str(r.path.clone())),
                            ("declaredAt", Value::str(at(r))),
                        ]),
                    ),
                    ("provenance", e.provenance.to_js()),
                ]),
            });
        }
    }

    if let Some(severity) = toggle(config, "unmatchedRoute") {
        let served: HashSet<&str> = routes.iter().map(|r| r.service.as_str()).collect();
        for call in http_calls(store, ws, &services)? {
            let target = match &call.host_services {
                Some(h) if h.len() == 1 => h[0].clone(),
                _ => continue,
            };
            if target == call.service
                || !served.contains(target.as_str())
                || !match_routes(&call, &routes).is_empty()
            {
                continue;
            }
            let file = file_of(&call.effect.symbol_id).to_string();
            let location = Location {
                file,
                start_line: call.effect.call_site.start_line,
                end_line: call.effect.call_site.end_line,
            };
            out.push(FindingFact {
                id: finding_id(
                    "unmatched-route-call",
                    &location,
                    std::slice::from_ref(&call.effect.symbol_id),
                ),
                rule_id: "unmatched-route-call".into(),
                severity: severity.clone(),
                message: format!(
                    "{} to {} on {target} matches no route {target} serves or declares",
                    call.method.clone().unwrap_or_else(|| "a request".into()),
                    call.target.path
                ),
                location,
                evidence: obj(vec![
                    ("caller", Value::str(call.effect.symbol_id.clone())),
                    ("target", Value::str(call.effect.target.clone())),
                    ("service", Value::str(target)),
                    ("host", Value::str(host_name(call.host))),
                    (
                        "method",
                        call.method.clone().map_or(Value::Null, Value::String),
                    ),
                    ("urlPath", Value::str(call.target.path.clone())),
                ]),
            });
        }
    }

    if let Some(severity) = toggle(config, "openapiDrift") {
        out.extend(openapi_drift(&routes, &severity));
    }
    if let Some(b) = config.get("serviceBoundary").as_object() {
        let severity = b
            .get("severity")
            .and_then(Value::as_str)
            .unwrap_or("warning");
        let allow: Vec<String> = b
            .get("allow")
            .and_then(Value::as_array)
            .unwrap_or_default()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        out.extend(boundary_findings(store, &services, severity, &allow)?);
    }

    // with one service, the other end of every topic is outside the workspace
    if let Some(severity) = toggle(config, "orphanTopic").filter(|_| services.len() > 1) {
        let consumers = consumers_by_topic(store)?;
        let mut published: indexmap::IndexMap<String, Site> = indexmap::IndexMap::new();
        for e in store.list_effects().map_err(se)? {
            if e.kind != "queue-publish" {
                continue;
            }
            for t in topics_of(&e.target) {
                published.entry(t).or_insert(Site {
                    file: file_of(&e.symbol_id).to_string(),
                    line: e.call_site.start_line,
                    symbol_id: e.symbol_id.clone(),
                });
            }
        }
        let mut orphan = |topic: &str, site: &Site, side: &str| {
            let location = Location {
                file: site.file.clone(),
                start_line: site.line,
                end_line: site.line,
            };
            out.push(FindingFact {
                id: finding_id(
                    "orphan-topic",
                    &location,
                    &[site.symbol_id.clone(), format!("topic:{topic}")],
                ),
                rule_id: "orphan-topic".into(),
                severity: severity.clone(),
                message: if side == "published" {
                    format!(
                        "topic {topic} is published but no service in the workspace consumes it"
                    )
                } else {
                    format!(
                        "topic {topic} is consumed but no service in the workspace publishes it"
                    )
                },
                location,
                evidence: obj(vec![
                    ("topic", Value::str(topic)),
                    ("side", Value::str(side)),
                    ("symbol", Value::str(site.symbol_id.clone())),
                ]),
            });
        };
        let mut p: Vec<(&String, &Site)> = published.iter().collect();
        p.sort_by(|a, b| js::cmp_utf16(a.0, b.0));
        for (t, site) in p {
            if !consumers.contains_key(t) {
                orphan(t, site, "published");
            }
        }
        let mut c: Vec<(&String, &Vec<crate::link::Consumer>)> = consumers.iter().collect();
        c.sort_by(|a, b| js::cmp_utf16(a.0, b.0));
        for (t, list) in c {
            if published.contains_key(t) {
                continue;
            }
            let first = &list[0];
            orphan(
                t,
                &Site {
                    file: first.file.clone(),
                    line: first.line,
                    symbol_id: first.id.clone(),
                },
                "consumed",
            );
        }
    }
    Ok(out)
}
