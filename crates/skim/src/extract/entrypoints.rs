//! Entry points of a TS/JS file (src/extract/entrypoints.ts): HTTP routes, queue consumers, cron jobs and decorated
//! handlers, with handles-route and consumes-queue edges from the registering symbol to the handler.
use indexmap::IndexMap;
use tsrs_ast::{self as ast, Kind, Node};
use tsrs_core::P;

use super::calls::{CallExtractor, CallSite, FileCalls};
use super::catalog::{call_args, static_text, ts_arg};
use super::modules::imported_package;
use super::program::Project;
use super::symbols::{Checkers, Ck, SymbolTable};
use super::util::{
    children, decl_name, decorators, expression, initializer, line_of, skip_cast, start, text_of,
};
use crate::js;
use crate::lang::args::{Arg, Decorator};
use crate::lang::catalog::{
    Catalog, EntryMatch, EntryView, On, Pattern, match_entries, route_entry,
};
use crate::lang::language_of;
use crate::model::{EdgeFact, EntryPointFact, Provenance, module_id};
use crate::re;
use crate::sort::sort_by;

const ROUTE_PACKAGES: &[&str] = &[
    "express",
    "express-serve-static-core",
    "fastify",
    "hono",
    "koa-router",
    "@koa/router",
];
const ROUTE_METHODS: &[&str] = &[
    "get", "post", "put", "patch", "delete", "all", "head", "options",
];
const NEXT_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

pub struct EntryPointFacts {
    pub entry_points: Vec<EntryPointFact>,
    /// handles-route and consumes-queue edges from the registering symbol to the handler.
    pub edges: Vec<EdgeFact>,
}

/// A property of an object literal: an initializer, a method (as itself) or the name of a shorthand property.
fn property(obj: Option<P<Node>>, name: &str) -> Option<P<Node>> {
    let obj = skip_cast(obj?);
    if obj.kind() != Kind::ObjectLiteralExpression {
        return None;
    }
    for &p in obj.properties() {
        match p.kind() {
            Kind::PropertyAssignment | Kind::MethodDeclaration => {
                if let Some(n) = decl_name(p)
                    && matches!(n.kind(), Kind::Identifier | Kind::StringLiteral)
                    && n.text() == name
                {
                    return if p.kind() == Kind::PropertyAssignment {
                        initializer(p)
                    } else {
                        Some(p)
                    };
                }
            }
            Kind::ShorthandPropertyAssignment if decl_name(p).is_some_and(|n| n.text() == name) => {
                return decl_name(p);
            }
            _ => {}
        }
    }
    None
}

fn getn(n: P<Node>) -> String {
    text_of(ast::get_source_file_of_node(n).expect("node in a file"), n)
}

fn receiver_text(call: P<Node>) -> Option<String> {
    let callee = expression(call)?;
    (callee.kind() == Kind::PropertyAccessExpression)
        .then(|| getn(skip_cast(callee.as_property_access_expression().expression)))
}

/// text.replace(/\s+/g, " ") without trimming.
fn spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if js::is_js_whitespace(c) {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

struct Collector<'x, 'a, 'p> {
    entry_points: IndexMap<String, EntryPointFact>,
    edges: IndexMap<String, EdgeFact>,
    sf: P<tsrs_ast::SourceFile>,
    ck: Ck,
    language: &'static str,
    file: &'x str,
    calls: &'x FileCalls,
    extractor: &'x CallExtractor<'a, 'p>,
    symbols: &'x SymbolTable<'p>,
    cx: &'x Checkers<'p>,
    catalog: &'x Catalog,
}

struct Deco {
    node: P<Node>,
    name: String,
    args: Vec<Arg>,
    modules: Vec<String>,
}

impl Collector<'_, '_, '_> {
    fn text(&self, expr: Option<P<Node>>) -> String {
        let Some(e) = expr else { return "?".into() };
        spaces(&static_text(Some(e), self.ck, 0).unwrap_or_else(|| getn(skip_cast(e))))
    }

    fn at_declaration(&self, n: P<Node>) -> Result<Option<String>, String> {
        Ok(self
            .symbols
            .for_file(self.file, self.cx)?
            .at_declaration(start(n)))
    }

    /// Symbol id of a handler expression: an inline function or a reference to a project function.
    fn handler_id(&self, expr: P<Node>) -> Result<Option<String>, String> {
        let e = skip_cast(expr);
        match e.kind() {
            Kind::ArrowFunction | Kind::FunctionExpression | Kind::MethodDeclaration => {
                self.at_declaration(e)
            }
            Kind::Identifier | Kind::PropertyAccessExpression => {
                self.extractor.project_symbol_of(e, self.ck)
            }
            _ => Ok(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        registrar: &str,
        handler: &str,
        kind: &str,
        retryable: bool,
        detail: &str,
        edge_kind: Option<&str>,
        at: P<Node>,
        confidence: f64,
    ) {
        let line = line_of(self.sf, start(at));
        let provenance = Provenance {
            source: "ast".into(),
            file: self.file.to_string(),
            start_line: line,
            end_line: line,
            confidence,
            detail: detail.to_string(),
        };
        let key = format!("{handler}|{kind}|{detail}");
        self.entry_points
            .entry(key)
            .or_insert_with(|| EntryPointFact {
                symbol_id: handler.to_string(),
                kind: kind.to_string(),
                retryable,
                detail: detail.to_string(),
                provenance: provenance.clone(),
            });
        if let Some(edge_kind) = edge_kind {
            let edge_key = format!("{registrar}|{handler}|{edge_kind}|{line}");
            self.edges.entry(edge_key).or_insert_with(|| EdgeFact {
                from_id: registrar.to_string(),
                to_id: handler.to_string(),
                kind: edge_kind.to_string(),
                dependency_types: None,
                provenance,
            });
        }
    }

    fn route(
        &mut self,
        site: &CallSite,
        method: &str,
        path: &str,
        handlers: &[P<Node>],
        confidence: f64,
    ) -> Result<(), String> {
        let r = route_entry(method, path);
        for &h in handlers {
            if let Some(id) = self.handler_id(h)? {
                self.add(
                    &site.from_id,
                    &id,
                    &r.kind,
                    r.retryable,
                    &r.detail,
                    Some("handles-route"),
                    site.node,
                    confidence,
                );
            }
        }
        Ok(())
    }

    fn matched(&mut self, registrar: &str, handler: &str, m: &EntryMatch, at: P<Node>) {
        let edge_kind = match m.kind.as_str() {
            "queue" => Some("consumes-queue"),
            "http" | "webhook" => Some("handles-route"),
            _ => None,
        };
        let own = handler == registrar;
        self.add(
            registrar,
            handler,
            &m.kind,
            m.retryable,
            &m.detail,
            if own { None } else { edge_kind },
            at,
            if own { 0.7 } else { 1.0 },
        );
    }

    fn decorators_of(&self, node: P<Node>) -> Vec<Deco> {
        decorators(node)
            .into_iter()
            .map(|d| {
                let e = expression(d).expect("decorator expression");
                let call = (e.kind() == Kind::CallExpression).then_some(e);
                let callee = match call {
                    Some(c) => expression(c).expect("callee"),
                    None => e,
                };
                // the import names the framework even when tsconfig paths resolve it to project source (a monorepo of
                // the framework)
                let pkg = imported_package(callee, self.ck.c())
                    .or_else(|| self.extractor.external_of(callee, self.ck).map(|x| x.pkg));
                Deco {
                    node: d,
                    name: getn(callee),
                    args: call
                        .map(|c| {
                            call_args(c)
                                .into_iter()
                                .map(|a| ts_arg(a, self.ck))
                                .collect()
                        })
                        .unwrap_or_default(),
                    modules: pkg.into_iter().collect(),
                }
            })
            .collect()
    }

    /// Decorated class methods: NestJS controllers and message handlers, and custom decorator rules.
    fn decorated(&mut self) -> Result<(), String> {
        let mut stack = vec![self.sf.as_node()];
        while let Some(node) = stack.pop() {
            if ast::is_class_like(node) {
                let class_decorators: Vec<Decorator> = self
                    .decorators_of(node)
                    .into_iter()
                    .map(|d| Decorator {
                        name: d.name,
                        args: d.args,
                    })
                    .collect();
                for &member in node.members() {
                    if member.kind() != Kind::MethodDeclaration || super::util::is_reparsed(member)
                    {
                        continue;
                    }
                    let Some(name) = decl_name(member).filter(|n| n.kind() == Kind::Identifier)
                    else {
                        continue;
                    };
                    let Some(id) = self.at_declaration(member)? else {
                        continue;
                    };
                    for d in self.decorators_of(member) {
                        let view = EntryView {
                            language: self.language,
                            name: &d.name,
                            args: &d.args,
                            modules: &d.modules,
                            class_decorators: &class_decorators,
                            target: name.text(),
                            on: On::Function,
                        };
                        for m in match_entries(self.catalog, Pattern::Decorator, &view) {
                            self.matched(&module_id(self.file), &id, &m, d.node);
                        }
                    }
                }
            }
            stack.extend(children(node).into_iter().rev());
        }
        Ok(())
    }

    fn queue(
        &mut self,
        site: &CallSite,
        detail: &str,
        handler: Option<P<Node>>,
    ) -> Result<(), String> {
        let id = match handler {
            Some(h) => self.handler_id(h)?,
            None => Some(site.from_id.clone()),
        };
        if let Some(id) = id {
            self.add(
                &site.from_id,
                &id,
                "queue",
                true,
                detail,
                handler.map(|_| "consumes-queue"),
                site.node,
                1.0,
            );
        }
        Ok(())
    }

    fn kafka_topic(&self, site: &CallSite) -> String {
        let recv = receiver_text(site.node);
        for other in &self.calls.calls {
            if other.from_id != site.from_id || receiver_text(other.node) != recv {
                continue;
            }
            if !other
                .targets
                .iter()
                .any(|t| t.external.as_ref().is_some_and(|x| x.member == "subscribe"))
            {
                continue;
            }
            let sub = call_args(other.node).first().copied();
            if let Some(topic) = property(sub, "topic").or_else(|| property(sub, "topics")) {
                return self.text(Some(topic));
            }
        }
        "?".into()
    }

    /// Custom call entry points from .skim-rules.yaml through the shared matcher.
    fn custom_call(&mut self, site: &CallSite, pkg: &str) -> Result<(), String> {
        let args = call_args(site.node);
        let ts_args: Vec<Arg> = args.iter().map(|a| ts_arg(*a, self.ck)).collect();
        let name = js::strip_ws(&getn(expression(site.node).expect("callee")));
        let modules = [pkg.to_string()];
        let view = EntryView {
            language: self.language,
            name: &name,
            args: &ts_args,
            modules: &modules,
            class_decorators: &[],
            target: "",
            on: On::Call,
        };
        for m in match_entries(self.catalog, Pattern::Call, &view) {
            // args.at(handler)
            let h = m.handler.and_then(|i| {
                let i = if i < 0 { args.len() as i64 + i } else { i };
                usize::try_from(i).ok().and_then(|i| args.get(i).copied())
            });
            let id = match h {
                Some(h) => self.handler_id(h)?,
                None => None,
            };
            self.matched(
                &site.from_id,
                id.as_deref().unwrap_or(&site.from_id),
                &m,
                site.node,
            );
        }
        Ok(())
    }

    fn visit_call(&mut self, site: &CallSite) -> Result<(), String> {
        let args = call_args(site.node);
        let arg = |i: usize| args.get(i).copied();
        for target in &site.targets {
            let Some(ext) = &target.external else {
                continue;
            };
            let (pkg, member) = (ext.pkg.as_str(), ext.member.as_str());
            self.custom_call(site, pkg)?;
            if ROUTE_PACKAGES.contains(&pkg)
                && ROUTE_METHODS.contains(&member)
                && site.node.kind() == Kind::CallExpression
            {
                if let Some(path) = static_text(arg(0), self.ck, 0) {
                    self.route(
                        site,
                        member,
                        &path,
                        args.get(1..).unwrap_or(&[]),
                        target.confidence,
                    )?;
                }
            } else if ROUTE_PACKAGES.contains(&pkg) && member == "route" && args.len() == 1 {
                let opts = arg(0);
                let handler = property(opts, "handler");
                let methods = property(opts, "method");
                let list: Vec<P<Node>> = match methods {
                    Some(m) if skip_cast(m).kind() == Kind::ArrayLiteralExpression => skip_cast(m)
                        .elements()
                        .iter()
                        .map(|e| skip_cast(*e))
                        .collect(),
                    Some(m) => vec![m],
                    None => vec![],
                };
                let path = self.text(property(opts, "url").or_else(|| property(opts, "path")));
                let handlers: Vec<P<Node>> = handler.into_iter().collect();
                for m in list {
                    let method = self.text(Some(m));
                    self.route(site, &method, &path, &handlers, target.confidence)?;
                }
            } else if (pkg == "kafkajs" || pkg == "kafka-lite") && member == "run" {
                let handler =
                    property(arg(0), "eachMessage").or_else(|| property(arg(0), "eachBatch"));
                let detail = format!("kafka:{}", self.kafka_topic(site));
                self.queue(site, &detail, handler)?;
            } else if pkg == "amqplib" && member == "consume" {
                let detail = format!("amqp:{}", self.text(arg(0)));
                self.queue(site, &detail, arg(1))?;
            } else if pkg == "bullmq" && member == "Worker" {
                let detail = format!("bullmq:{}", self.text(arg(0)));
                self.queue(site, &detail, arg(1))?;
            } else if pkg == "sqs-consumer" && member == "create" {
                let detail = format!("sqs:{}", self.text(property(arg(0), "queueUrl")));
                let handler = property(arg(0), "handleMessage")
                    .or_else(|| property(arg(0), "handleMessageBatch"));
                self.queue(site, &detail, handler)?;
            } else if matches!(
                pkg,
                "@smithy/smithy-client" | "@aws-sdk/smithy-client" | "@aws-sdk/client-sqs"
            ) {
                if member == "send"
                    && let Some(cmd) = arg(0).filter(|c| c.kind() == Kind::NewExpression)
                    && self
                        .extractor
                        .external_of(expression(cmd).expect("constructor"), self.ck)
                        .is_some_and(|x| x.member == "ReceiveMessageCommand")
                {
                    let detail = format!(
                        "sqs:{}",
                        self.text(property(call_args(cmd).first().copied(), "QueueUrl"))
                    );
                    self.queue(site, &detail, None)?;
                }
            } else if matches!(pkg, "global" | "node" | "bun-types") {
                if member == "setInterval" {
                    let detail = format!("interval:{}", self.text(arg(1)));
                    self.cron(site, &detail, arg(0))?;
                }
            } else if pkg == "node-cron" && member == "schedule" {
                let detail = format!("cron:{}", self.text(arg(0)));
                self.cron(site, &detail, arg(1))?;
            } else if pkg == "cron" && (member == "CronJob" || member == "from") {
                let opts = if args.len() == 1 { arg(0) } else { None };
                let detail = format!(
                    "cron:{}",
                    self.text(if opts.is_some() {
                        property(opts, "cronTime")
                    } else {
                        arg(0)
                    })
                );
                self.cron(
                    site,
                    &detail,
                    if opts.is_some() {
                        property(opts, "onTick")
                    } else {
                        arg(1)
                    },
                )?;
            }
        }
        Ok(())
    }

    /// Inline cron callbacks are not symbols, so the registering symbol is the entry point.
    fn cron(
        &mut self,
        site: &CallSite,
        detail: &str,
        handler: Option<P<Node>>,
    ) -> Result<(), String> {
        let id = match handler {
            Some(h) => self.handler_id(h)?,
            None => None,
        }
        .unwrap_or_else(|| site.from_id.clone());
        let confidence = if id == site.from_id { 0.7 } else { 1.0 };
        self.add(
            &site.from_id,
            &id,
            "cron",
            false,
            detail,
            None,
            site.node,
            confidence,
        );
        Ok(())
    }

    /// Next.js app router: exported GET/POST/... functions of app/**/route.ts.
    fn next_routes(&mut self) -> Result<(), String> {
        let Some(m) = re!(r"(^|\/)app\/(.*\/)?route\.(ts|tsx|js|mjs)$").exec(self.file) else {
            return Ok(());
        };
        let dir = m.get(2).unwrap_or_default();
        let group = re!(r"^\(.*\)$");
        let segments: Vec<&str> = dir
            .split('/')
            .filter(|s| !s.is_empty() && !group.test(s))
            .collect();
        let path = format!("/{}", segments.join("/"));
        let table = self.symbols.for_file(self.file, self.cx)?;
        for s in &table.symbols {
            if !s.exported
                || !NEXT_METHODS.contains(&s.name.as_str())
                || s.id != format!("{}#{}", self.file, s.name)
            {
                continue;
            }
            let r = route_entry(&s.name, &path);
            let line = s.range.start_line;
            let provenance = Provenance {
                source: "ast".into(),
                file: self.file.to_string(),
                start_line: line,
                end_line: line,
                confidence: 1.0,
                detail: r.detail.clone(),
            };
            self.entry_points.insert(
                format!("{}|{}|{}", s.id, r.kind, r.detail),
                EntryPointFact {
                    symbol_id: s.id.clone(),
                    kind: r.kind.clone(),
                    retryable: r.retryable,
                    detail: r.detail.clone(),
                    provenance: provenance.clone(),
                },
            );
            self.edges.insert(
                format!("route|{}", s.id),
                EdgeFact {
                    from_id: module_id(self.file),
                    to_id: s.id.clone(),
                    kind: "handles-route".into(),
                    dependency_types: None,
                    provenance,
                },
            );
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub fn extract_entry_points(
    project: &Project,
    file: &str,
    calls: &FileCalls,
    extractor: &CallExtractor,
    symbols: &SymbolTable,
    cx: &Checkers,
    catalog: &Catalog,
) -> Result<EntryPointFacts, String> {
    let mut c = Collector {
        entry_points: IndexMap::new(),
        edges: IndexMap::new(),
        sf: project.source_file(file)?,
        ck: cx.of(file)?,
        language: language_of(file)
            .and_then(|l| l.name())
            .expect("a project file has a language"),
        file,
        calls,
        extractor,
        symbols,
        cx,
        catalog,
    };
    for site in &calls.calls {
        c.visit_call(site)?;
    }
    c.next_routes()?;
    c.decorated()?;
    Ok(EntryPointFacts {
        entry_points: sort_by(c.entry_points.into_values().collect(), |e| {
            crate::keys![&e.symbol_id, &e.kind, &e.detail]
        }),
        edges: sort_by(c.edges.into_values().collect(), |e| {
            crate::keys![&e.from_id, &e.to_id, &e.kind, e.provenance.start_line]
        }),
    })
}

#[cfg(test)]
mod tests {
    use crate::extract::calls::CallExtractor;
    use crate::extract::effects::extract_effects;
    use crate::extract::entrypoints::extract_entry_points;
    use crate::extract::modules::ModuleResolver;
    use crate::extract::program::Project;
    use crate::extract::refs::RefExtractor;
    use crate::extract::symbols::{Checkers, SymbolTable};
    use crate::extract::testkit::{Scenario, diff_lists};
    use crate::js::{self, Value};
    use crate::lang::catalog::compile_catalog;
    use crate::manifests::ManifestIndex;
    use crate::model::{EdgeFact, EffectFact, EntryPointFact, RefFact};
    use crate::workspace::{discover_files, load_workspace};
    use std::collections::BTreeMap;

    /// Edges (imports, calls, entry points), refs, effects and entry points of every project file of the fact
    /// scenarios, against the reference extractors (yp/factgen.ts).
    #[test]
    fn behavior_facts_match_reference() {
        let cases = js::parse_json(include_str!("../../tests/fixtures/ts-facts.json")).unwrap();
        let mut failures = Vec::new();
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for sc in cases.as_array().unwrap() {
            let scenario = Scenario::create(sc, "beh");
            let name = sc
                .as_object()
                .unwrap()
                .get("name")
                .unwrap()
                .as_str()
                .unwrap();
            let ws = load_workspace(&scenario.dir).unwrap();
            let catalog = compile_catalog(&ws.config);
            let manifests = ManifestIndex::new(&ws);
            let want_projects = sc
                .as_object()
                .unwrap()
                .get("projects")
                .unwrap()
                .as_array()
                .unwrap();
            for (wp, want) in ws.projects.iter().zip(want_projects) {
                let project = Project::load(wp, &discover_files(&ws, wp).unwrap()).unwrap();
                let resolver = ModuleResolver::new(
                    &project,
                    &manifests,
                    &ws.config.strings("exoticRequireStrings"),
                );
                let table = SymbolTable::new(&project);
                let cx = Checkers::new(&project);
                let calls = CallExtractor::new(&project, &table, &cx);
                let refs = RefExtractor::new(&project, &table, &cx);
                for (f, w) in want
                    .as_object()
                    .unwrap()
                    .get("facts")
                    .unwrap()
                    .as_object()
                    .unwrap()
                    .iter()
                {
                    let w = w.as_object().unwrap();
                    let f = f.as_str();
                    let label = format!("{name} {f}");
                    let fc = calls.for_file(f).unwrap();
                    let entry =
                        extract_entry_points(&project, f, &fc, &calls, &table, &cx, &catalog)
                            .unwrap();
                    let fx = extract_effects(&project, f, &fc, &calls, &cx, &catalog).unwrap();
                    // the reference's effect without a kind (an Object.prototype member of a method table)
                    let kindless = |e: &Value| !e.as_object().unwrap().contains_key("kind");
                    let want_effects: Vec<Value> = w
                        .get("effects")
                        .unwrap()
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|e| !kindless(e))
                        .cloned()
                        .collect();
                    let want_kindless = w
                        .get("effects")
                        .unwrap()
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(kindless);
                    assert_eq!(fx.kindless, want_kindless, "{label}: kindless effect");
                    *counts.entry("kindless").or_default() += usize::from(want_kindless);
                    let edges: Vec<Value> = resolver
                        .edges(f, &cx)
                        .unwrap()
                        .iter()
                        .chain(&fc.edges)
                        .chain(&entry.edges)
                        .map(EdgeFact::to_js)
                        .collect();
                    let got = [
                        ("edges", edges),
                        (
                            "refs",
                            refs.for_file(f)
                                .unwrap()
                                .iter()
                                .map(RefFact::to_js)
                                .collect(),
                        ),
                        (
                            "effects",
                            fx.effects.iter().map(EffectFact::to_js).collect(),
                        ),
                        (
                            "entryPoints",
                            entry
                                .entry_points
                                .iter()
                                .map(EntryPointFact::to_js)
                                .collect(),
                        ),
                    ];
                    for (key, got) in got {
                        let want = if key == "effects" {
                            &want_effects
                        } else {
                            w.get(key).unwrap().as_array().unwrap()
                        };
                        *counts.entry(key).or_default() += want.len();
                        diff_lists(&format!("{label} {key}"), &got, want, &mut failures);
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        eprintln!("{counts:?}");
    }
}
