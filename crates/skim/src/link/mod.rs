//! Cross-service links (src/link/link.ts): services, routes (code and OpenAPI), and the calls-route,
//! publishes-to and uses-table edges between them.

pub mod catalog;
pub mod openapi;
pub mod services;
pub mod urls;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::fsx;
use crate::scan::conceal::{Concealer, Files};
use crate::store::Store;
use crate::workspace::Workspace;
use skim_core::js;
use skim_core::jsre::JsRegex;
use skim_core::model::{
    EdgeFact, EffectFact, EntryPointFact, Provenance, RouteFact, ServiceFact, SymbolFact, route_key,
};

use catalog::{Catalog, read_catalog};
use openapi::{declared_routes, is_api_spec};
use services::{discover_services, service_of};
use urls::{HttpTarget, match_path, normalize_path, parse_http_target};

/// Hosts that name a service inside the deployment: no dot, or a cluster/internal suffix.
static INTERNAL_HOST: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(r"^(localhost|127\.0\.0\.1|\[::1\]|[\w-]+|[\w.-]+\.(internal|local|svc|cluster\.local|lan))(:\d+)?$", "").unwrap()
});
/// Prefixes skim puts on queue topics of consumers (entry point details).
static TOPIC_PREFIX: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^(kafka|amqp|bullmq|sqs|nest|celery):", "").unwrap());
static TOPIC_JUNK: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"[\s()${}]", "").unwrap());
static CODE_ROUTE: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^([A-Z]+) (\/\S*)$", "").unwrap());
static PORT: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r":\d+$", "").unwrap());
static HOST_SPLIT: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new("[.:]", "").unwrap());

pub type Result<T> = std::result::Result<T, String>;

fn se(e: crate::store::StoreError) -> String {
    e.to_string()
}

pub struct Links {
    pub services: Vec<ServiceFact>,
    pub routes: Vec<RouteFact>,
    pub edges: Vec<EdgeFact>,
    /// API documents and catalog files that could not be used, as caveats.
    pub warnings: Vec<String>,
}

impl Links {
    fn conceal(&mut self, c: &Concealer) -> Result<()> {
        // what a file of the index says was concealed with its facts
        let mut documents: HashMap<String, Files> = HashMap::new();
        let mut hide = |s: &mut String, file: &str| -> Result<()> {
            if !documents.contains_key(file) {
                let mut own = Files::new();
                if c.store.get_file(file).map_err(se)?.is_none() {
                    own.insert(file.to_string());
                }
                documents.insert(file.to_string(), own);
            }
            *s = c.text(s, &documents[file])?;
            Ok(())
        };
        for r in &mut self.routes {
            for s in [&mut r.path, &mut r.api, &mut r.provenance.detail] {
                hide(s, &r.provenance.file)?;
            }
        }
        for k in self
            .services
            .iter_mut()
            .filter_map(|s| s.component.as_mut())
        {
            let own = [&mut k.owner, &mut k.system, &mut k.lifecycle];
            for s in own
                .into_iter()
                .chain([&mut k.provenance.detail])
                .chain(&mut k.provides_apis)
                .chain(&mut k.consumes_apis)
            {
                hide(s, &k.provenance.file)?;
            }
        }
        for e in &mut self.edges {
            hide(&mut e.provenance.detail, &e.provenance.file)?;
        }
        for w in &mut self.warnings {
            *w = c.message(w)?;
        }
        Ok(())
    }

    /// A digest of everything replace_links stores, to tell whether the stored links are these.
    pub fn key(&self) -> String {
        let part = |v: Vec<js::Value>| js::Value::Array(v).to_json();
        skim_core::model::sha256(&format!(
            "[{},{},{}]",
            part(self.services.iter().map(ServiceFact::to_js).collect()),
            part(self.routes.iter().map(RouteFact::to_js).collect()),
            part(self.edges.iter().map(EdgeFact::to_js).collect()),
        ))
    }
}

/// How a call's host was resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostMatch {
    Wildcard,
    Configured,
    Named,
    Internal,
    External,
}

#[derive(Clone, Debug)]
pub struct HttpCall {
    pub effect: EffectFact,
    pub service: String,
    pub method: Option<String>,
    pub target: HttpTarget,
    /// Services the host resolves to; None when any service may serve it.
    pub host_services: Option<Vec<String>>,
    pub host: HostMatch,
}

fn file_of(symbol_id: &str) -> &str {
    &symbol_id[..symbol_id.find('#').unwrap_or(0)]
}

/// Topics of a consumer entry point detail or queue effect target: prefix removed, comma lists split.
pub fn topics_of(text: &str) -> Vec<String> {
    let rest = match TOPIC_PREFIX.exec(text) {
        Some(m) => js::slice_utf16(text, m.end(), usize::MAX),
        None => text.to_string(),
    };
    rest.split(',')
        .map(|t| js::trim(t).to_string())
        .filter(|t| !t.is_empty() && t != "?" && !TOPIC_JUNK.test(t))
        .collect()
}

/// Routes served in code: HTTP and webhook entry points whose detail is "METHOD /path".
fn code_routes(entries: &[EntryPointFact], services: &[ServiceFact]) -> Result<Vec<RouteFact>> {
    let mut out = Vec::new();
    for e in entries {
        if e.kind != "http" && e.kind != "webhook" {
            continue;
        }
        let Some(m) = CODE_ROUTE.exec(&e.detail) else {
            continue;
        };
        out.push(RouteFact {
            service: service_of(services, file_of(&e.symbol_id))?.name.clone(),
            method: m.get(1).unwrap(),
            path: normalize_path(&m.get(2).unwrap()),
            handler_id: e.symbol_id.clone(),
            api: String::new(),
            deprecated: false,
            schema_hash: String::new(),
            provenance: e.provenance.clone(),
        });
    }
    Ok(out)
}

/// Outbound HTTP calls with a static path, their method, and the services their host can mean.
pub fn http_calls(
    store: &Store,
    ws: &Workspace,
    services: &[ServiceFact],
) -> Result<Vec<HttpCall>> {
    http_calls_from(&store.list_effects().map_err(se)?, ws, services)
}

fn http_calls_from(
    effects: &[EffectFact],
    ws: &Workspace,
    services: &[ServiceFact],
) -> Result<Vec<HttpCall>> {
    let mut hosts: HashMap<String, String> = HashMap::new();
    for (service, list) in &ws.service_hosts {
        if !services.iter().any(|s| &s.name == service) {
            let names: Vec<&str> = services.iter().map(|s| s.name.as_str()).collect();
            return Err(format!(
                "skim.workspace.yaml: services.{service} names no service; services are {}",
                names.join(", ")
            ));
        }
        for h in list {
            hosts.insert(js::to_lower(h), service.clone());
        }
    }
    let mut out = Vec::new();
    for effect in effects {
        if effect.kind != "http-out" {
            continue;
        }
        let Some(target) = parse_http_target(&effect.target) else {
            continue;
        };
        let (host_services, host) = resolve_host(target.host.as_deref(), &hosts, services);
        let service = service_of(services, file_of(&effect.symbol_id))?
            .name
            .clone();
        let method = if effect.operation == "request" {
            None
        } else {
            Some(effect.operation.to_uppercase())
        };
        out.push(HttpCall {
            effect: effect.clone(),
            service,
            method,
            target,
            host_services,
            host,
        });
    }
    Ok(out)
}

fn resolve_host(
    host: Option<&str>,
    configured: &HashMap<String, String>,
    services: &[ServiceFact],
) -> (Option<Vec<String>>, HostMatch) {
    let Some(host) = host else {
        return (None, HostMatch::Wildcard);
    };
    let no_port = match PORT.exec(host) {
        Some(m) => js::slice_utf16(host, 0, m.start()),
        None => host.to_string(),
    };
    if let Some(svc) = configured.get(host).or_else(|| configured.get(&no_port)) {
        return (Some(vec![svc.clone()]), HostMatch::Configured);
    }
    if !INTERNAL_HOST.test(host) {
        return (Some(Vec::new()), HostMatch::External);
    }
    let label = match HOST_SPLIT.exec(host) {
        Some(m) => js::slice_utf16(host, 0, m.start()),
        None => host.to_string(),
    };
    if services.iter().any(|s| s.name == label) {
        (Some(vec![label]), HostMatch::Named)
    } else {
        (None, HostMatch::Internal)
    }
}

/// The routes a call can reach, most specific path first: every route tied at the best literal-segment count.
pub fn match_routes<'a>(call: &HttpCall, routes: &'a [RouteFact]) -> Vec<&'a RouteFact> {
    let mut best = -1;
    let mut out = Vec::new();
    for r in routes {
        if let Some(hs) = &call.host_services
            && !hs.contains(&r.service)
        {
            continue;
        }
        if let Some(m) = &call.method
            && &r.method != m
            && r.method != "ALL"
        {
            continue;
        }
        let score = match_path(&r.path, &call.target.path);
        if score < 0 || score < best {
            continue;
        }
        if score > best {
            out.clear();
        }
        best = score;
        out.push(r);
    }
    out
}

/// Confidence of a call-to-route link: lower when the host or method is not literal, split across ties.
fn link_confidence(call: &HttpCall, keys: usize) -> f64 {
    let host = match call.host {
        HostMatch::Configured => 1.0,
        HostMatch::Named => 0.9,
        HostMatch::Wildcard => 0.8,
        HostMatch::Internal => 0.6,
        HostMatch::External => 0.0,
    };
    let method = if call.method.is_none() { 0.7 } else { 1.0 };
    js::math_round((host * method * 100.0) / keys as f64) / 100.0
}

/// Provenance location of an effect: its symbol's file and its call site lines.
fn located(e: &EffectFact, source: &str, confidence: f64, detail: String) -> Provenance {
    Provenance {
        source: source.to_string(),
        file: file_of(&e.symbol_id).to_string(),
        start_line: e.call_site.start_line,
        end_line: e.call_site.end_line,
        confidence,
        detail,
    }
}

fn rkey(r: &RouteFact) -> String {
    route_key(&r.service, &r.method, &r.path)
}

/// uses-table edges: from each symbol with a database effect on a named table to the table and view symbols
/// .sql files declare with that name (case-insensitive; an unqualified name also matches qualified ones).
fn table_edges(store: &Store, effects: &[EffectFact]) -> Result<Vec<EdgeFact>> {
    let mut by_name: HashMap<String, Vec<SymbolFact>> = HashMap::new();
    for t in store.list_tables().map_err(se)? {
        let qualified = js::to_lower(&t.id[t.id.find('#').map_or(0, |i| i + 1)..]);
        by_name
            .entry(qualified.clone())
            .or_default()
            .push(t.clone());
        if let Some(dot) = qualified.rfind('.') {
            by_name
                .entry(qualified[dot + 1..].to_string())
                .or_default()
                .push(t);
        }
    }
    let mut edges: IndexMap<String, EdgeFact> = IndexMap::new();
    for e in effects {
        if (e.kind != "db-read" && e.kind != "db-write") || e.target == "?" {
            continue;
        }
        let candidates: Vec<&SymbolFact> = by_name
            .get(&js::to_lower(&e.target))
            .map(|v| v.iter().filter(|t| t.id != e.symbol_id).collect())
            .unwrap_or_default();
        let names = candidates
            .iter()
            .map(|t| js::to_lower(&t.id[t.id.find('#').map_or(0, |i| i + 1)..]))
            .collect::<HashSet<_>>()
            .len();
        for t in candidates {
            let key = format!("{}|{}|{}", e.symbol_id, t.id, e.call_site.start_line);
            let prev = edges.get(&key);
            let mut ops: Vec<String> = Vec::new();
            if let Some(p) = prev {
                for o in p
                    .provenance
                    .detail
                    .split(' ')
                    .next()
                    .unwrap_or_default()
                    .split(',')
                {
                    if !ops.iter().any(|x| x == o) {
                        ops.push(o.to_string());
                    }
                }
            }
            if !ops.contains(&e.operation) {
                ops.push(e.operation.clone());
            }
            js::sort_strings(&mut ops);
            let confidence =
                js::math_round((e.provenance.confidence * 100.0) / names as f64) / 100.0;
            let ambiguous = if names > 1 {
                format!(" (ambiguous: {names} tables named {})", e.target)
            } else {
                String::new()
            };
            let edge = EdgeFact {
                from_id: e.symbol_id.clone(),
                to_id: t.id.clone(),
                kind: "uses-table".into(),
                dependency_types: None,
                provenance: located(
                    e,
                    &e.provenance.source,
                    prev.map_or(1.0, |p| p.provenance.confidence)
                        .min(confidence),
                    format!("{} {}{ambiguous}", ops.join(","), e.target),
                ),
            };
            edges.insert(key, edge);
        }
    }
    Ok(edges.into_values().collect())
}

/// A queue consumer of a topic.
#[derive(Clone, Debug, PartialEq)]
pub struct Consumer {
    pub id: String,
    pub file: String,
    pub line: i64,
    pub source: String,
}

/// Queue consumers by topic: entry points (handler symbols) and queue-consume effects of symbols that register none.
pub fn consumers_by_topic(store: &Store) -> Result<IndexMap<String, Vec<Consumer>>> {
    let entries = store.list_entry_points().map_err(se)?;
    let effects = store.list_effects().map_err(se)?;
    consumers_by_topic_from(store, &entries, &effects)
}

fn consumers_by_topic_from(
    store: &Store,
    entries: &[EntryPointFact],
    effects: &[EffectFact],
) -> Result<IndexMap<String, Vec<Consumer>>> {
    let mut out: IndexMap<String, Vec<Consumer>> = IndexMap::new();
    let mut add = |topic: String, c: Consumer| {
        let list = out.entry(topic).or_default();
        if !list.iter().any(|x| x.id == c.id) {
            list.push(c);
        }
    };
    for e in entries {
        if e.kind != "queue" {
            continue;
        }
        for t in topics_of(&e.detail) {
            add(
                t,
                Consumer {
                    id: e.symbol_id.clone(),
                    file: e.provenance.file.clone(),
                    line: e.provenance.start_line,
                    source: e.provenance.source.clone(),
                },
            );
        }
    }
    let mut registering: HashSet<String> = store
        .list_edges(Some("consumes-queue"))
        .map_err(se)?
        .into_iter()
        .map(|e| e.from_id)
        .collect();
    registering.extend(
        entries
            .iter()
            .filter(|e| e.kind == "queue")
            .map(|e| e.symbol_id.clone()),
    );
    for e in effects {
        if e.kind != "queue-consume" || registering.contains(&e.symbol_id) {
            continue;
        }
        for t in topics_of(&e.target) {
            add(
                t,
                Consumer {
                    id: e.symbol_id.clone(),
                    file: file_of(&e.symbol_id).to_string(),
                    line: e.call_site.start_line,
                    source: e.provenance.source.clone(),
                },
            );
        }
    }
    Ok(out)
}

/// Routes declared by OpenAPI documents: each catalog API entity's definition, served by the service whose
/// Component provides the API (else the service owning the definition), and every other OpenAPI-named file.
fn declared_routes_of(
    ws: &Workspace,
    files: &[String],
    catalog: &Catalog,
    services: &[ServiceFact],
    warnings: &mut Vec<String>,
) -> Result<Vec<RouteFact>> {
    let mut by_entity: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    let mut apis: Vec<_> = catalog.apis.values().collect();
    // the reference's comparator (a.name < b.name ? -1 : 1) with the engine's stable sort
    apis.sort_by(|a, b| {
        if js::cmp_utf16(&a.name, &b.name).is_lt() {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Greater
        }
    });
    for api in apis {
        let Some(def) = &api.definition else { continue };
        if def.file != api.provenance.file {
            by_entity.insert(def.file.clone());
        }
        let providers: Vec<&ServiceFact> = services
            .iter()
            .filter(|s| {
                s.component
                    .as_ref()
                    .is_some_and(|c| c.provides_apis.contains(&api.name))
            })
            .collect();
        if providers.len() > 1 {
            let names: Vec<&str> = providers.iter().map(|s| s.name.as_str()).collect();
            warnings.push(format!(
                "catalog: API {} is provided by {}; its routes are attributed to {}",
                api.name,
                names.join(", "),
                providers[0].name
            ));
        }
        let service = match providers.first() {
            Some(p) => p.name.clone(),
            None => service_of(services, &def.file)?.name.clone(),
        };
        match declared_routes(&def.file, &def.text, &service, &api.name, def.line_offset) {
            Ok(r) => out.extend(r),
            Err(m) => warnings.push(format!("API document skipped: {m}")),
        }
    }
    for file in files
        .iter()
        .filter(|f| is_api_spec(f) && !by_entity.contains(*f))
    {
        let service = service_of(services, file)?.name.clone();
        let text = fsx::read_utf8(Path::new(&ws.abs_path(file)?))
            .map_err(|m| format!("API document skipped: {m}"));
        match text.and_then(|t| {
            declared_routes(file, &t, &service, "", 0)
                .map_err(|m| format!("API document skipped: {m}"))
        }) {
            Ok(r) => out.extend(r),
            Err(m) => warnings.push(m),
        }
    }
    Ok(out)
}

/// "; api payments-api (owner group:payments)" for a route an API entity declares, "" otherwise.
fn api_note(matched: &[&RouteFact], services: &[ServiceFact]) -> String {
    let apis: BTreeSet<Vec<u16>> = matched
        .iter()
        .filter(|r| !r.api.is_empty())
        .map(|r| r.api.encode_utf16().collect())
        .collect();
    if apis.is_empty() {
        return String::new();
    }
    let owners: BTreeSet<Vec<u16>> = matched
        .iter()
        .filter(|r| !r.api.is_empty())
        .map(|r| {
            services
                .iter()
                .find(|s| s.name == r.service)
                .and_then(|s| s.component.as_ref())
                .map(|c| c.owner.clone())
                .unwrap_or_default()
        })
        .filter(|o| !o.is_empty())
        .map(|o| o.encode_utf16().collect())
        .collect();
    let join = |s: &BTreeSet<Vec<u16>>| {
        s.iter()
            .map(|u| String::from_utf16_lossy(u))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let owner = if owners.is_empty() {
        String::new()
    } else {
        format!(" (owner {})", join(&owners))
    };
    format!("; api {}{owner}", join(&apis))
}

/// A digest of the workspace-level inputs to build_links (outside stored code facts): workspace service_hosts,
/// discovered service manifest paths, catalog-info.yaml files (and any local definition files they reference),
/// and OpenAPI/Swagger documents. When facts are unchanged and this digest matches the stored meta("links_inputs"),
/// build_links would produce the exact same Links and warnings, so a clean read can skip rebuilding them.
pub fn links_inputs_key(ws: &Workspace, files: &[String]) -> Result<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut hosts: Vec<(&str, &[String])> = ws
        .service_hosts
        .iter()
        .map(|(svc, list)| (svc.as_str(), list.as_slice()))
        .collect();
    hosts.sort_by(|a, b| js::cmp_utf16(a.0, b.0));
    for (svc, list) in hosts {
        parts.push(format!(
            "host:{}=[{}]",
            js::quote(svc),
            list.iter()
                .map(|h| js::quote(h))
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    let catalog = read_catalog(ws, files)?;
    let mut by_entity: HashSet<String> = HashSet::new();
    let mut catalog_files: Vec<String> = Vec::new();
    for f in files {
        let base = catalog::basename(f);
        if matches!(base, "package.json" | "go.mod" | "pyproject.toml") {
            parts.push(format!("manifest:{}", js::quote(f)));
        }
        if base == "catalog-info.yaml" || base == "catalog-info.yml" {
            let text = fsx::read_utf8(Path::new(&ws.abs_path(f)?))?;
            catalog_files.push(format!(
                "catalog:{}={}",
                js::quote(f),
                skim_core::model::sha256(&text)
            ));
        }
    }
    parts.extend(catalog_files);
    let mut apis: Vec<_> = catalog.apis.values().collect();
    apis.sort_by(|a, b| js::cmp_utf16(&a.name, &b.name));
    for api in apis {
        if let Some(def) = &api.definition
            && def.file != api.provenance.file
        {
            by_entity.insert(def.file.clone());
            parts.push(format!(
                "def:{}={}",
                js::quote(&def.file),
                skim_core::model::sha256(&def.text)
            ));
        }
    }
    for f in files
        .iter()
        .filter(|f| is_api_spec(f) && !by_entity.contains(*f))
    {
        let digest = match fsx::read_utf8(Path::new(&ws.abs_path(f)?)) {
            Ok(t) => format!("ok:{}", skim_core::model::sha256(&t)),
            Err(m) => format!("err:{m}"),
        };
        parts.push(format!("api:{}={}", js::quote(f), js::quote(&digest)));
    }
    Ok(skim_core::model::sha256(&parts.join("\n")))
}

/// Services, routes (code and OpenAPI) and the edges linking them.
/// The documents routes and components are declared in are no facts of the store, so what they hold is concealed here.
pub fn build_links(
    ws: &Workspace,
    store: &Store,
    files: &[String],
    concealer: &Concealer,
) -> Result<Links> {
    let catalog = read_catalog(ws, files)?;
    let mut warnings = catalog.warnings.clone();
    let services = {
        let mut warn = |m: String| warnings.push(m);
        discover_services(ws, files, &catalog.components, &mut warn)
    };
    for s in &services {
        let Some(c) = &s.component else { continue };
        for name in c.provides_apis.iter().chain(&c.consumes_apis) {
            if !catalog.apis.contains_key(name) {
                warnings.push(format!("catalog: {}: Component {} names API {name}, which no catalog-info.yaml declares", c.provenance.file, s.name));
            }
        }
    }
    let entries = store.list_entry_points().map_err(se)?;
    let effects = store.list_effects().map_err(se)?;
    let mut routes = code_routes(&entries, &services)?;
    routes.extend(declared_routes_of(
        ws,
        files,
        &catalog,
        &services,
        &mut warnings,
    )?);
    let mut edges = Vec::new();
    for call in http_calls_from(&effects, ws, &services)? {
        let matched = match_routes(&call, &routes);
        let mut keys: Vec<String> = Vec::new();
        for r in &matched {
            let k = rkey(r);
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
        js::sort_strings(&mut keys);
        for key in &keys {
            let of_key: Vec<&RouteFact> = matched
                .iter()
                .copied()
                .filter(|r| &rkey(r) == key)
                .collect();
            let via_code = of_key.iter().any(|r| !r.handler_id.is_empty());
            let source = if via_code {
                call.effect.provenance.source.clone()
            } else {
                "declaration".to_string()
            };
            let detail = format!(
                "{} {}{}",
                call.method.as_deref().unwrap_or("?"),
                call.effect.target,
                api_note(&of_key, &services)
            );
            edges.push(EdgeFact {
                from_id: call.effect.symbol_id.clone(),
                to_id: key.clone(),
                kind: "calls-route".into(),
                dependency_types: None,
                provenance: located(
                    &call.effect,
                    &source,
                    link_confidence(&call, keys.len()),
                    detail,
                ),
            });
        }
    }
    edges.extend(table_edges(store, &effects)?);
    let consumers = consumers_by_topic_from(store, &entries, &effects)?;
    for e in &effects {
        if e.kind != "queue-publish" {
            continue;
        }
        for topic in topics_of(&e.target) {
            for c in consumers.get(&topic).map(Vec::as_slice).unwrap_or_default() {
                if c.id == e.symbol_id {
                    continue;
                }
                edges.push(EdgeFact {
                    from_id: e.symbol_id.clone(),
                    to_id: c.id.clone(),
                    kind: "publishes-to".into(),
                    dependency_types: None,
                    provenance: located(e, &e.provenance.source, 1.0, topic.clone()),
                });
            }
        }
    }
    let mut links = Links {
        services,
        routes,
        edges,
        warnings,
    };
    links.conceal(concealer)?;
    Ok(links)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmpdir::TmpDir;
    use crate::workspace::load_workspace;
    use skim_core::js::Value;
    use skim_core::model::{FileFact, ProjectFact, from_js};

    fn arr<'a>(v: &'a Value, k: &str) -> &'a [Value] {
        v.as_object()
            .unwrap()
            .get(k)
            .and_then(Value::as_array)
            .unwrap_or_default()
    }

    fn run(sc: &Value) -> String {
        let o = sc.as_object().unwrap();
        let root = TmpDir::new(&format!(
            "links-{}",
            o.get("name").unwrap().as_str().unwrap()
        ));
        let files = o.get("files").unwrap().as_object().unwrap();
        for (p, c) in files.iter() {
            let path = root.join(&p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, c.as_str().unwrap()).unwrap();
        }
        let out = (|| -> Result<Value> {
            let ws = load_workspace(&root.to_string_lossy())?;
            let store = crate::store::open_database(":memory:").map_err(se)?;
            let facts = o.get("facts").unwrap();
            let mut names: Vec<String> = files
                .keys()
                .into_iter()
                .filter(|f| f != "skim.workspace.yaml")
                .collect();
            js::sort_strings(&mut names);
            store
                .transaction(|| -> std::result::Result<(), crate::store::StoreError> {
                    for p in &ws.projects {
                        store.upsert_project(&ProjectFact {
                            name: p.name.clone(),
                            path: p.path.clone(),
                        })?;
                    }
                    let syms: Vec<_> = arr(facts, "symbols").iter().map(from_js::symbol).collect();
                    let mut owned: Vec<String> = Vec::new();
                    for s in &syms {
                        if !owned.contains(&s.file) {
                            owned.push(s.file.clone());
                        }
                    }
                    for f in owned {
                        let project = ws
                            .projects
                            .iter()
                            .find(|p| p.prefix.is_empty() || f.starts_with(&p.prefix))
                            .unwrap()
                            .name
                            .clone();
                        store.upsert_file(&FileFact {
                            path: f,
                            project,
                            language: "x".into(),
                            content_hash: "c".into(),
                            merkle_hash: "m".into(),
                            secrets: false,
                            concealed: false,
                        })?;
                    }
                    let symbols: Vec<(&SymbolFact, &str)> = syms.iter().map(|s| (s, "")).collect();
                    store.upsert_symbols(&symbols)?;
                    for e in arr(facts, "effects") {
                        store.upsert_effect(&from_js::effect(e))?;
                    }
                    for e in arr(facts, "entryPoints") {
                        store.upsert_entry_point(&from_js::entry_point(e))?;
                    }
                    for e in arr(facts, "edges") {
                        store.upsert_edge(&from_js::edge(e))?;
                    }
                    Ok(())
                })
                .map_err(se)?;
            let l = build_links(&ws, &store, &names, &Concealer::over(&ws, &store)?)?;
            let mut r = js::Object::new();
            r.insert(
                "services".into(),
                Value::Array(l.services.iter().map(ServiceFact::to_js).collect()),
            );
            r.insert(
                "routes".into(),
                Value::Array(l.routes.iter().map(RouteFact::to_js).collect()),
            );
            r.insert(
                "edges".into(),
                Value::Array(l.edges.iter().map(EdgeFact::to_js).collect()),
            );
            r.insert(
                "warnings".into(),
                Value::Array(l.warnings.into_iter().map(Value::String).collect()),
            );
            Ok(Value::Object(r))
        })();
        match out {
            Ok(v) => v.to_json(),
            Err(m) => Value::String(format!("ERR {m}")).to_json(),
        }
    }

    /// Workspaces with stored facts and the reference's buildLinks result for each (tests/fixtures/links.json).
    #[test]
    fn links_match_reference() {
        let cases = js::parse_json(include_str!("../../tests/fixtures/links.json")).unwrap();
        let mut failures = Vec::new();
        for sc in cases.as_array().unwrap() {
            let want = sc.as_object().unwrap().get("expected").unwrap().to_json();
            let got = run(sc);
            if got != want {
                failures.push(format!(
                    "{}\n want={want}\n  got={got}",
                    sc.as_object()
                        .unwrap()
                        .get("name")
                        .unwrap()
                        .as_str()
                        .unwrap()
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn urls_match_reference_tests() {
        assert_eq!(
            parse_http_target("http://Payments.internal:8000/payments/${id}/refund?x=1"),
            Some(HttpTarget {
                host: Some("payments.internal:8000".into()),
                path: "/payments/{}/refund".into()
            })
        );
        assert_eq!(
            parse_http_target("${process.env.PAYMENTS_URL}/payments"),
            Some(HttpTarget {
                host: None,
                path: "/payments".into()
            })
        );
        assert_eq!(
            parse_http_target("{base}/v1/items/{item_id}"),
            Some(HttpTarget {
                host: None,
                path: "/v1/items/{}".into()
            })
        );
        assert_eq!(parse_http_target("url"), None);
        assert_eq!(normalize_path("/orders/:id/"), "/orders/{}");
        assert_eq!(normalize_path("/items/<int:item_id>"), "/items/{}");
        assert_eq!(match_path("/payments/{}", "/payments/abc"), 1);
        assert_eq!(match_path("/payments/abc", "/payments/{}"), -1);
    }
}
