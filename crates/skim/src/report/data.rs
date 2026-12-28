//! Everything the report shows, from the current index (src/report/data.ts).

use std::collections::BTreeMap;

use crate::blast::blast::BlastReport;
use crate::error::Result;
use crate::link::services::service_of;
use crate::nav::context::NavContext;
use crate::nav::overview::overview;
use crate::ops::{CheckOptions, Session, check, resolve_base};
use crate::review::change::analyze_change;
use crate::rules::rule::rule_family;
use crate::scan::conceal::Concealer;
use crate::slice::slice::DEFAULT_DEPTH;
use crate::slice::target::{display_target, line_target};
use skim_core::js::{self, Value, cmp_utf16};
use skim_core::output::packet::obj;

use super::layout::{GEdge, GNode, Graph};

pub struct Language {
    pub language: String,
    pub files: usize,
    pub depth: String,
}

pub struct Project {
    pub name: String,
    pub owner: String,
    pub files: usize,
    pub symbols: usize,
    pub languages: Vec<Language>,
}

pub struct ServiceRow {
    pub name: String,
    pub dir: String,
    pub manifest: String,
    pub owner: String,
    pub system: String,
    pub lifecycle: String,
}

pub struct Link {
    pub kind: &'static str,
    pub from_service: String,
    pub to_service: String,
    pub from: String,
    pub to: String,
    pub detail: String,
    pub at: String,
}

pub struct Finding {
    pub id: String,
    pub rule_id: String,
    pub family: String,
    pub severity: String,
    pub message: String,
    pub at: String,
    pub risk: i64,
    pub reachable: bool,
    pub owners: Vec<String>,
    pub triage: String,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EffectRow {
    pub kind: String,
    pub operation: String,
    pub target: String,
    pub idempotent: bool,
}

pub struct EntryRow {
    pub kind: String,
    pub detail: String,
    pub target: String,
    pub retryable: bool,
    pub effects: Vec<EffectRow>,
}

pub struct ReportData {
    /// HEAD commit sha of the workspace root, or None outside git.
    pub commit: Option<String>,
    pub projects: Vec<Project>,
    pub services: Vec<ServiceRow>,
    /// Service-level links: HTTP calls to routes and publishes to consumers, one per call site.
    pub links: Vec<Link>,
    pub modules: Graph,
    pub findings: Vec<Finding>,
    pub entry_points: Vec<EntryRow>,
    pub blast: Option<BlastReport>,
}

fn num(n: usize) -> Value {
    Value::Number(n as f64)
}

fn s(v: &str) -> Value {
    Value::str(v)
}

impl ReportData {
    /// Every text of the page that can quote source, without the secrets of the files it names.
    pub fn conceal(&mut self, c: &Concealer) -> Result<()> {
        let hide = |place: &str, s: &mut String| -> Result<()> {
            *s = c.beside(place, s)?;
            Ok(())
        };
        for l in &mut self.links {
            hide(&l.from, &mut l.detail)?;
        }
        for f in &mut self.findings {
            hide(&f.at, &mut f.message)?;
        }
        for e in &mut self.entry_points {
            hide(&e.target, &mut e.detail)?;
            for x in &mut e.effects {
                hide(&e.target, &mut x.target)?;
            }
        }
        if let Some(b) = &mut self.blast {
            c.also_at(&b.base, &b.changed_files)?;
            for l in &mut b.links {
                hide(&l.subject.clone(), &mut l.reason)?;
            }
            for e in &mut b.entry_points {
                hide(&e.target, &mut e.detail)?;
            }
            for s in &mut b.symbols {
                let before = s.signature.0.iter_mut();
                for t in s.reasons.iter_mut().chain(before).chain(&mut s.signature.1) {
                    hide(&s.target, t)?;
                }
                for e in &mut s.entry_points {
                    hide(&e.target, &mut e.detail)?;
                }
                for e in s
                    .effects_added
                    .iter_mut()
                    .chain(&mut s.effects_removed)
                    .chain(&mut s.effects_transitive)
                {
                    hide(&s.target, &mut e.target)?;
                }
            }
            for e in b
                .lost
                .entries
                .iter_mut()
                .chain(&mut b.lost.still)
                .chain(&mut b.lost.moved_entries)
            {
                hide(&e.at, &mut e.detail)?;
            }
            for e in b.lost.effects.iter_mut().chain(&mut b.lost.moved_effects) {
                hide(&e.at, &mut e.effect)?;
            }
        }
        Ok(())
    }

    /// The JSON embedded in the page for the in-page filters.
    pub fn to_js(&self) -> Value {
        let arr = |v: Vec<Value>| Value::Array(v);
        obj(vec![
            ("commit", self.commit.as_deref().map_or(Value::Null, s)),
            (
                "projects",
                arr(self
                    .projects
                    .iter()
                    .map(|p| {
                        obj(vec![
                            ("name", s(&p.name)),
                            ("owner", s(&p.owner)),
                            ("files", num(p.files)),
                            ("symbols", num(p.symbols)),
                            (
                                "languages",
                                arr(p
                                    .languages
                                    .iter()
                                    .map(|l| {
                                        obj(vec![
                                            ("language", s(&l.language)),
                                            ("files", num(l.files)),
                                            ("depth", s(&l.depth)),
                                        ])
                                    })
                                    .collect()),
                            ),
                        ])
                    })
                    .collect()),
            ),
            (
                "services",
                arr(self
                    .services
                    .iter()
                    .map(|x| {
                        obj(vec![
                            ("name", s(&x.name)),
                            ("dir", s(&x.dir)),
                            ("manifest", s(&x.manifest)),
                            ("owner", s(&x.owner)),
                            ("system", s(&x.system)),
                            ("lifecycle", s(&x.lifecycle)),
                        ])
                    })
                    .collect()),
            ),
            (
                "links",
                arr(self
                    .links
                    .iter()
                    .map(|l| {
                        obj(vec![
                            ("kind", s(l.kind)),
                            ("fromService", s(&l.from_service)),
                            ("toService", s(&l.to_service)),
                            ("from", s(&l.from)),
                            ("to", s(&l.to)),
                            ("detail", s(&l.detail)),
                            ("at", s(&l.at)),
                        ])
                    })
                    .collect()),
            ),
            (
                "modules",
                obj(vec![
                    (
                        "nodes",
                        arr(self
                            .modules
                            .nodes
                            .iter()
                            .map(|n| obj(vec![("id", s(&n.id)), ("label", s(&n.label))]))
                            .collect()),
                    ),
                    (
                        "edges",
                        arr(self
                            .modules
                            .edges
                            .iter()
                            .map(|e| obj(vec![("from", s(&e.from)), ("to", s(&e.to))]))
                            .collect()),
                    ),
                ]),
            ),
            (
                "findings",
                arr(self
                    .findings
                    .iter()
                    .map(|f| {
                        obj(vec![
                            ("id", s(&f.id)),
                            ("ruleId", s(&f.rule_id)),
                            ("family", s(&f.family)),
                            ("severity", s(&f.severity)),
                            ("message", s(&f.message)),
                            ("at", s(&f.at)),
                            ("risk", Value::Number(f.risk as f64)),
                            ("reachable", Value::Bool(f.reachable)),
                            ("owners", arr(f.owners.iter().map(|o| s(o)).collect())),
                            ("triage", s(&f.triage)),
                        ])
                    })
                    .collect()),
            ),
            (
                "entryPoints",
                arr(self
                    .entry_points
                    .iter()
                    .map(|e| {
                        obj(vec![
                            ("kind", s(&e.kind)),
                            ("detail", s(&e.detail)),
                            ("target", s(&e.target)),
                            ("retryable", Value::Bool(e.retryable)),
                            (
                                "effects",
                                arr(e
                                    .effects
                                    .iter()
                                    .map(|x| {
                                        obj(vec![
                                            ("kind", s(&x.kind)),
                                            ("operation", s(&x.operation)),
                                            ("target", s(&x.target)),
                                            ("idempotent", Value::Bool(x.idempotent)),
                                        ])
                                    })
                                    .collect()),
                            ),
                        ])
                    })
                    .collect()),
            ),
            (
                "blast",
                self.blast.as_ref().map_or(Value::Null, BlastReport::to_js),
            ),
        ])
    }
}

/// Everything the report shows, from the current index; deterministic for the same index and repository.
pub fn report_data(session: &Session, base: Option<&str>) -> Result<ReportData> {
    let ws = &session.workspace;
    let store = &session.store;
    let mut symbols_per_project: BTreeMap<String, usize> = BTreeMap::new();
    for sym in store.list_symbols(None)? {
        if sym.kind == "module" {
            continue;
        }
        *symbols_per_project
            .entry(
                ws.project_of(&sym.file)
                    .map(|p| p.name.clone())
                    .unwrap_or_default(),
            )
            .or_default() += 1;
    }
    let graph = crate::slice::graph::CallGraph::new(store);
    let ctx = NavContext::new(store, ws, &graph);
    let ov = overview(&ctx, "")?;
    let mut projects = Vec::new();
    for p in ov
        .data
        .as_object()
        .and_then(|o| o.get("projects"))
        .and_then(Value::as_array)
        .unwrap_or(&[])
    {
        let o = p.as_object().expect("project object");
        let str_of = |k: &str| {
            o.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let name = str_of("name");
        projects.push(Project {
            owner: str_of("owner"),
            files: o.get("files").and_then(Value::as_f64).unwrap_or(0.0) as usize,
            symbols: symbols_per_project.get(&name).copied().unwrap_or(0),
            languages: o
                .get("languages")
                .and_then(Value::as_array)
                .unwrap_or(&[])
                .iter()
                .map(|l| {
                    let l = l.as_object().expect("language object");
                    Language {
                        language: l
                            .get("language")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        files: l.get("files").and_then(Value::as_f64).unwrap_or(0.0) as usize,
                        depth: l
                            .get("depth")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                    }
                })
                .collect(),
            name,
        });
    }

    let services = store.list_services()?;
    let route_service: BTreeMap<String, String> = store
        .list_routes()?
        .into_iter()
        .map(|r| {
            (
                format!("route:{} {} {}", r.service, r.method, r.path),
                r.service,
            )
        })
        .collect();
    let mut links = Vec::new();
    for kind in ["calls-route", "publishes-to"] {
        for e in store.list_edges(Some(kind))? {
            let to_service = if kind == "calls-route" {
                route_service.get(&e.to_id).cloned().unwrap_or_else(|| {
                    e.to_id["route:".len()..]
                        .split(' ')
                        .next()
                        .unwrap_or_default()
                        .to_string()
                })
            } else {
                service_of(
                    &services,
                    &e.to_id[..e.to_id.find('#').unwrap_or(e.to_id.len())],
                )?
                .name
                .clone()
            };
            links.push(Link {
                kind: if kind == "calls-route" {
                    "calls-route"
                } else {
                    "publishes-to"
                },
                from_service: service_of(&services, &e.provenance.file)?.name.clone(),
                to_service,
                from: display_target(&e.from_id),
                to: if kind == "calls-route" {
                    e.to_id["route:".len()..].to_string()
                } else {
                    display_target(&e.to_id)
                },
                detail: e.provenance.detail.clone(),
                at: line_target(
                    &e.provenance.file,
                    e.provenance.start_line,
                    e.provenance.start_line,
                ),
            });
        }
    }
    links.sort_by(|a, b| {
        a.kind
            .cmp(b.kind)
            .then_with(|| cmp_utf16(&a.from_service, &b.from_service))
            .then_with(|| cmp_utf16(&a.at, &b.at))
            .then_with(|| cmp_utf16(&a.to, &b.to))
    });

    let g =
        crate::graph::graph::build_graph(&ctx, crate::graph::graph::GraphLevel::Module, None, 1)?;
    let modules = Graph {
        nodes: g
            .nodes
            .iter()
            .map(|n| GNode {
                id: n.id.clone(),
                label: n.label.clone(),
            })
            .collect(),
        edges: g
            .edges
            .iter()
            .map(|e| GEdge {
                from: e.from.clone(),
                to: e.to.clone(),
            })
            .collect(),
    };
    let mut findings = Vec::new();
    for f in check(
        session,
        &CheckOptions {
            all: true,
            ..Default::default()
        },
    )?
    .findings
    {
        findings.push(Finding {
            id: f.finding.id.clone(),
            family: rule_family(&f.finding.rule_id)?.id.to_string(),
            rule_id: f.finding.rule_id.clone(),
            severity: f.finding.severity.clone(),
            message: f.finding.message.clone(),
            at: line_target(
                &f.finding.location.file,
                f.finding.location.start_line,
                f.finding.location.start_line,
            ),
            risk: f.risk,
            reachable: f.reachable,
            owners: f
                .owner
                .as_ref()
                .map(|o| {
                    if o.is_unknown() {
                        vec!["unknown (git blame could not read it)".into()]
                    } else {
                        o.owners.clone()
                    }
                })
                .unwrap_or_default(),
            triage: f
                .triage
                .as_ref()
                .map_or("open".to_string(), |t| t.status.clone()),
        });
    }

    let mut entry_points = Vec::new();
    for e in store.list_entry_points()? {
        let mut effects: BTreeMap<String, EffectRow> = BTreeMap::new();
        for p in graph.transitive_effects(&e.symbol_id, DEFAULT_DEPTH)? {
            let row = EffectRow {
                kind: p.effect.kind.clone(),
                operation: p.effect.operation.clone(),
                target: p.effect.target.clone(),
                idempotent: p.effect.idempotent,
            };
            let key = obj(vec![
                ("kind", s(&row.kind)),
                ("operation", s(&row.operation)),
                ("target", s(&row.target)),
                ("idempotent", Value::Bool(row.idempotent)),
            ])
            .to_json();
            effects.insert(key, row);
        }
        let mut keys: Vec<String> = effects.keys().cloned().collect();
        js::sort_strings(&mut keys);
        entry_points.push(EntryRow {
            kind: e.kind.clone(),
            detail: e.detail.clone(),
            target: display_target(&e.symbol_id),
            retryable: e.retryable,
            effects: keys.iter().map(|k| effects[k].clone()).collect(),
        });
    }
    entry_points.sort_by(|a, b| {
        cmp_utf16(&a.target, &b.target)
            .then_with(|| cmp_utf16(&a.kind, &b.kind))
            .then_with(|| cmp_utf16(&a.detail, &b.detail))
    });

    let blast = match base {
        None => None,
        Some(b) => {
            let base = resolve_base(session, Some(b))?;
            let head = crate::ops::head_revision(session, None)?;
            Some(analyze_change(&session.change_context(), &base, &head, false)?.report)
        }
    };
    Ok(ReportData {
        commit: crate::git::try_git(&ws.root, &["rev-parse", "--verify", "--quiet", "HEAD"])
            .map_err(|e| e.to_string())?,
        projects,
        services: services
            .iter()
            .map(|x| ServiceRow {
                name: x.name.clone(),
                dir: x.dir.clone(),
                manifest: x.manifest.clone(),
                owner: x
                    .component
                    .as_ref()
                    .map(|c| c.owner.clone())
                    .unwrap_or_default(),
                system: x
                    .component
                    .as_ref()
                    .map(|c| c.system.clone())
                    .unwrap_or_default(),
                lifecycle: x
                    .component
                    .as_ref()
                    .map(|c| c.lifecycle.clone())
                    .unwrap_or_default(),
            })
            .collect(),
        links,
        modules,
        findings,
        entry_points,
        blast,
    })
}
