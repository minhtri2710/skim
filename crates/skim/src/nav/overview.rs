//! A skeleton of each project: languages, directories, entry points, most-imported modules and side effects
//! (src/nav/overview.ts).

use std::collections::HashSet;

use super::context::NavContext;
use super::files::{in_scope, workspace_files};
use crate::error::Result;
use crate::lang::depth_of;
use crate::slice::target::display_target;
use skim_core::js::{self, Value};
use skim_core::model::ServiceFact;
use skim_core::output::packet::{NextStep, Packet, Section, obj};

const DIRS: usize = 30;
const ENTRIES: usize = 30;
const MODULES: usize = 15;

/// Directory of a logical path at most depth segments below the project prefix.
fn dir_of(file: &str, prefix: &str, depth: usize) -> String {
    let mut rest: Vec<&str> = file[prefix.len()..].split('/').collect();
    rest.pop();
    format!(
        "{prefix}{}",
        if rest.is_empty() {
            ".".to_string()
        } else {
            rest.into_iter().take(depth).collect::<Vec<_>>().join("/")
        }
    )
}

/// Counts in first-seen order.
fn count<K: Clone + Eq + std::hash::Hash>(items: impl IntoIterator<Item = K>) -> Vec<(K, usize)> {
    let mut idx: std::collections::HashMap<K, usize> = std::collections::HashMap::new();
    let mut out: Vec<(K, usize)> = Vec::new();
    for k in items {
        match idx.get(&k) {
            Some(i) => out[*i].1 += 1,
            None => {
                idx.insert(k.clone(), out.len());
                out.push((k, 1));
            }
        }
    }
    out
}

struct ServiceOverview {
    name: String,
    dir: String,
    owner: String,
    system: String,
    lifecycle: String,
    provides_apis: Vec<String>,
    consumes_apis: Vec<String>,
}

fn service_overview(s: &ServiceFact) -> ServiceOverview {
    let c = s.component.as_ref();
    ServiceOverview {
        name: s.name.clone(),
        dir: s.dir.clone(),
        owner: c.map_or(String::new(), |c| c.owner.clone()),
        system: c.map_or(String::new(), |c| c.system.clone()),
        lifecycle: c.map_or(String::new(), |c| c.lifecycle.clone()),
        provides_apis: c.map_or(vec![], |c| c.provides_apis.clone()),
        consumes_apis: c.map_or(vec![], |c| c.consumes_apis.clone()),
    }
}

/// "payments (payments/)  owner group:payments, system shop, lifecycle production; provides payments-api"
fn service_line(s: &ServiceOverview) -> String {
    let mut fields = Vec::new();
    if !s.owner.is_empty() {
        fields.push(format!("owner {}", s.owner));
    }
    if !s.system.is_empty() {
        fields.push(format!("system {}", s.system));
    }
    if !s.lifecycle.is_empty() {
        fields.push(format!("lifecycle {}", s.lifecycle));
    }
    let mut apis = Vec::new();
    if !s.provides_apis.is_empty() {
        apis.push(format!("provides {}", s.provides_apis.join(", ")));
    }
    if !s.consumes_apis.is_empty() {
        apis.push(format!("consumes {}", s.consumes_apis.join(", ")));
    }
    format!(
        "{} ({}){}{}",
        s.name,
        if s.dir.is_empty() { "." } else { &s.dir },
        if fields.is_empty() {
            "  no catalog entity".to_string()
        } else {
            format!("  {}", fields.join(", "))
        },
        if apis.is_empty() {
            String::new()
        } else {
            format!("; {}", apis.join("; "))
        }
    )
}

fn num(n: usize) -> Value {
    Value::Number(n as f64)
}

struct Project {
    name: String,
    path: String,
    owner: String,
    services: Vec<ServiceOverview>,
    files: usize,
    languages: Vec<(String, usize, &'static str)>,
    directories: Vec<(String, usize)>,
    entry_points: Vec<(String, String, String, bool)>,
    top_modules: Vec<(String, usize)>,
    effects: Vec<(String, usize, usize)>,
}

pub fn overview(ctx: &NavContext, scope: &str) -> Result<Packet> {
    let all: Vec<String> = workspace_files(ctx.workspace)?
        .into_iter()
        .filter(|f| in_scope(f, scope))
        .collect();
    let indexed: std::collections::HashMap<String, String> = ctx
        .store
        .list_files()?
        .into_iter()
        .map(|f| (f.path, f.language))
        .collect();
    let imports = ctx.store.list_edges(Some("imports"))?;
    let pairs: Vec<(String, usize)> = count(
        imports
            .iter()
            .filter(|e| !e.to_id.starts_with("ext:") && !e.to_id.starts_with("unresolved:"))
            .map(|e| {
                format!(
                    "{}\0{}",
                    &e.from_id[..e.from_id.find('#').unwrap_or(0)],
                    &e.to_id[..e.to_id.find('#').unwrap_or(0)]
                )
            }),
    );
    let dependents = count(
        pairs
            .iter()
            .map(|(k, _)| k[k.find('\0').unwrap_or(0) + 1..].to_string()),
    );
    let entries = ctx.store.list_entry_points()?;
    let effects = ctx.store.list_effects()?;
    let services = ctx.store.list_services()?;
    let mut projects: Vec<Project> = Vec::new();
    for p in &ctx.workspace.projects {
        let files: Vec<&String> = all.iter().filter(|f| f.starts_with(&p.prefix)).collect();
        if files.is_empty() {
            continue;
        }
        let own_files: HashSet<&str> = files.iter().map(|f| f.as_str()).collect();
        let own: Vec<&ServiceFact> = services
            .iter()
            .filter(|s| {
                ctx.workspace
                    .project_of(&s.dir)
                    .is_some_and(|q| std::ptr::eq(q, p))
            })
            .collect();
        let mut languages: Vec<(String, usize, &'static str)> = count(files.iter().map(|f| {
            indexed
                .get(f.as_str())
                .cloned()
                .unwrap_or_else(|| "other".into())
        }))
        .into_iter()
        .map(|(language, n)| {
            let depth = if language == "other" {
                "unindexed"
            } else {
                depth_of(&language)
            };
            (language, n, depth)
        })
        .collect();
        languages.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| js::cmp_utf16(&a.0, &b.0)));
        let mut directories = count(files.iter().map(|f| dir_of(f, &p.prefix, 2)));
        directories.sort_by(|a, b| js::cmp_utf16(&a.0, &b.0));
        let mut top: Vec<(String, usize)> = dependents
            .iter()
            .filter(|(f, _)| own_files.contains(f.as_str()))
            .cloned()
            .collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| js::cmp_utf16(&a.0, &b.0)));
        top.truncate(MODULES);
        let in_p =
            |e: &skim_core::model::EffectFact| own_files.contains(e.provenance.file.as_str());
        let mut fx: Vec<(String, usize, usize)> =
            count(effects.iter().filter(|e| in_p(e)).map(|e| e.kind.clone()))
                .into_iter()
                .map(|(kind, n)| {
                    let non = effects
                        .iter()
                        .filter(|e| e.kind == kind && !e.idempotent && in_p(e))
                        .count();
                    (kind, n, non)
                })
                .collect();
        fx.sort_by(|a, b| js::cmp_utf16(&a.0, &b.0));
        projects.push(Project {
            name: p.name.clone(),
            path: p.path.clone(),
            owner: own
                .iter()
                .find(|s| s.dir == p.prefix)
                .and_then(|s| s.component.as_ref())
                .map_or(String::new(), |c| c.owner.clone()),
            services: own.iter().map(|s| service_overview(s)).collect(),
            files: files.len(),
            languages,
            directories,
            entry_points: entries
                .iter()
                .filter(|e| own_files.contains(e.provenance.file.as_str()))
                .map(|e| {
                    (
                        display_target(&e.symbol_id),
                        e.kind.clone(),
                        e.detail.clone(),
                        e.retryable,
                    )
                })
                .collect(),
            top_modules: top,
            effects: fx,
        });
    }
    let mut sections: Vec<Section> = Vec::new();
    for (at, p) in projects.iter().enumerate() {
        let at = at.to_string();
        let of = |key: &'static str| ["projects", at.as_str(), key];
        let name = if p.name.is_empty() {
            String::new()
        } else {
            format!("{}: ", p.name)
        };
        let declared: Vec<&ServiceOverview> = p
            .services
            .iter()
            .filter(|s| {
                !s.owner.is_empty()
                    || !s.system.is_empty()
                    || !s.lifecycle.is_empty()
                    || s.provides_apis.len() + s.consumes_apis.len() > 0
            })
            .collect();
        sections.push(
            Section {
                title: format!(
                    "{name}{} files{}",
                    p.files,
                    if p.owner.is_empty() {
                        String::new()
                    } else {
                        format!(", owner {}", p.owner)
                    }
                ),
                priority: 3,
                lines: p
                    .languages
                    .iter()
                    .map(|l| format!("{}: {} files ({})", l.0, l.1, l.2))
                    .collect(),
                essential: false,
                citations: Vec::new(),
                claim: None,
                ..Section::default()
            }
            .items(&of("languages"), 0, 0..p.languages.len()),
        );
        if !declared.is_empty() {
            sections.push(
                Section {
                    title: format!("{name}Services ({})", p.services.len()),
                    priority: 2,
                    lines: p.services.iter().map(service_line).collect(),
                    essential: false,
                    citations: Vec::new(),
                    claim: None,
                    ..Section::default()
                }
                .items(&of("services"), 0, 0..p.services.len()),
            );
        }
        sections.push(
            Section::new(
                format!("{name}Directories ({})", p.directories.len()),
                p.directories
                    .iter()
                    .take(DIRS)
                    .map(|d| format!("{}/  {} files", d.0, d.1))
                    .collect(),
            )
            .items(&of("directories"), 0, 0..p.directories.len().min(DIRS)),
        );
        sections.push(
            Section {
                title: format!("{name}Entry points ({})", p.entry_points.len()),
                priority: 2,
                lines: if p.entry_points.is_empty() {
                    vec!["none found".into()]
                } else {
                    p.entry_points
                        .iter()
                        .take(ENTRIES)
                        .map(|e| {
                            format!(
                                "{} {}{}  -> {}",
                                e.1,
                                e.2,
                                if e.3 { " (retryable)" } else { "" },
                                e.0
                            )
                        })
                        .collect()
                },
                essential: false,
                citations: Vec::new(),
                claim: None,
                ..Section::default()
            }
            .items(&of("entryPoints"), 0, 0..p.entry_points.len().min(ENTRIES)),
        );
        sections.push(
            Section {
                title: format!("{name}Most imported modules"),
                priority: 1,
                lines: if p.top_modules.is_empty() {
                    vec!["no internal imports".into()]
                } else {
                    p.top_modules
                        .iter()
                        .map(|m| format!("{}  {} dependents", m.0, m.1))
                        .collect()
                },
                essential: false,
                citations: Vec::new(),
                claim: None,
                ..Section::default()
            }
            .items(&of("topModules"), 0, 0..p.top_modules.len()),
        );
        sections.push(
            Section {
                title: format!("{name}Side effects"),
                priority: 1,
                lines: if p.effects.is_empty() {
                    vec!["none found".into()]
                } else {
                    p.effects
                        .iter()
                        .map(|e| format!("{}: {} call sites, {} not idempotent", e.0, e.1, e.2))
                        .collect()
                },
                essential: false,
                citations: Vec::new(),
                claim: None,
                ..Section::default()
            }
            .items(&of("effects"), 0, 0..p.effects.len()),
        );
    }
    let mut next: Vec<NextStep> = Vec::new();
    if let Some(first) = projects.first() {
        if let Some(e) = first.entry_points.first() {
            next.push(NextStep::new(
                "slice",
                vec![
                    ("target", Value::str(e.0.clone())),
                    ("mode", Value::str("forward")),
                    ("effects", Value::Bool(true)),
                ],
            ));
        }
        if let Some(m) = first.top_modules.first() {
            next.push(NextStep::new(
                "deps",
                vec![("file", Value::str(m.0.clone()))],
            ));
        }
    }
    next.push(NextStep::new("check", vec![]));
    let data = obj(vec![
        ("scope", Value::str(scope)),
        (
            "projects",
            Value::Array(
                projects
                    .iter()
                    .map(|p| {
                        obj(vec![
                            ("name", Value::str(p.name.clone())),
                            ("path", Value::str(p.path.clone())),
                            ("owner", Value::str(p.owner.clone())),
                            (
                                "services",
                                Value::Array(
                                    p.services
                                        .iter()
                                        .map(|s| {
                                            obj(vec![
                                                ("name", Value::str(s.name.clone())),
                                                ("dir", Value::str(s.dir.clone())),
                                                ("owner", Value::str(s.owner.clone())),
                                                ("system", Value::str(s.system.clone())),
                                                ("lifecycle", Value::str(s.lifecycle.clone())),
                                                (
                                                    "providesApis",
                                                    Value::Array(
                                                        s.provides_apis
                                                            .iter()
                                                            .cloned()
                                                            .map(Value::String)
                                                            .collect(),
                                                    ),
                                                ),
                                                (
                                                    "consumesApis",
                                                    Value::Array(
                                                        s.consumes_apis
                                                            .iter()
                                                            .cloned()
                                                            .map(Value::String)
                                                            .collect(),
                                                    ),
                                                ),
                                            ])
                                        })
                                        .collect(),
                                ),
                            ),
                            ("files", num(p.files)),
                            (
                                "languages",
                                Value::Array(
                                    p.languages
                                        .iter()
                                        .map(|l| {
                                            obj(vec![
                                                ("language", Value::str(l.0.clone())),
                                                ("files", num(l.1)),
                                                ("depth", Value::str(l.2)),
                                            ])
                                        })
                                        .collect(),
                                ),
                            ),
                            (
                                "directories",
                                Value::Array(
                                    p.directories
                                        .iter()
                                        .map(|d| {
                                            obj(vec![
                                                ("dir", Value::str(d.0.clone())),
                                                ("files", num(d.1)),
                                            ])
                                        })
                                        .collect(),
                                ),
                            ),
                            (
                                "entryPoints",
                                Value::Array(
                                    p.entry_points
                                        .iter()
                                        .map(|e| {
                                            obj(vec![
                                                ("target", Value::str(e.0.clone())),
                                                ("kind", Value::str(e.1.clone())),
                                                ("detail", Value::str(e.2.clone())),
                                                ("retryable", Value::Bool(e.3)),
                                            ])
                                        })
                                        .collect(),
                                ),
                            ),
                            (
                                "topModules",
                                Value::Array(
                                    p.top_modules
                                        .iter()
                                        .map(|m| {
                                            obj(vec![
                                                ("file", Value::str(m.0.clone())),
                                                ("dependents", num(m.1)),
                                            ])
                                        })
                                        .collect(),
                                ),
                            ),
                            (
                                "effects",
                                Value::Array(
                                    p.effects
                                        .iter()
                                        .map(|e| {
                                            obj(vec![
                                                ("kind", Value::str(e.0.clone())),
                                                ("count", num(e.1)),
                                                ("nonIdempotent", num(e.2)),
                                            ])
                                        })
                                        .collect(),
                                ),
                            ),
                        ])
                    })
                    .collect(),
            ),
        ),
    ]);
    Ok(Packet {
        title: format!(
            "overview{}: {} project{}, {} files",
            if scope.is_empty() {
                String::new()
            } else {
                format!(" of {scope}")
            },
            projects.len(),
            if projects.len() == 1 { "" } else { "s" },
            all.len()
        ),
        sections: if sections.is_empty() {
            vec![Section::new(
                "Projects",
                vec![format!(
                    "no files{}",
                    if scope.is_empty() {
                        String::new()
                    } else {
                        format!(" under {scope}")
                    }
                )],
            )]
        } else {
            sections
        },
        evidence: vec![],
        caveats: vec![],
        next,
        data,
    })
}
