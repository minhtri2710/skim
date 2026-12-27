//! A symbol's contract from indexed facts: signature, the entry points it is or that reach it, its effects, callers,
//! dependencies, the tests that reach it and its impact (transitive callers, across service links). Each part says
//! what was found, what is absent and what the index could not resolve (unknown); lists are capped with counts.

use std::collections::{BTreeMap, BTreeSet};

use super::context::{NavContext, symbol_evidence};
use super::outline::effect_text;
use super::surface::{capped, capped_data, dynamic_target};
use crate::error::Result;
use crate::lang::syntax::FUNCTION_VALUE;
use crate::lang::{language_of, records_unresolved};
use crate::link::services::service_of;
use crate::slice::claims;
use crate::slice::graph::Direction;
use crate::slice::slice::DEFAULT_DEPTH;
use crate::slice::target::{display_target, resolve_target};
use skim_core::js::Value;
use skim_core::output::packet::{EvidenceSource, NextStep, Packet, STATIC_CAVEAT, Section, obj};

fn st(s: impl Into<String>) -> Value {
    Value::String(s.into())
}

fn strs(v: &[String]) -> Value {
    Value::Array(v.iter().cloned().map(Value::String).collect())
}

/// Said wherever reaching tests are listed, in the section's title and beside the list in the data, so a budget that
/// keeps the list keeps it.
const REACH_NOTE: &str = "reaching it is no proof they would fail if it broke";

/// Said instead of "every call resolved" for a language whose unresolved calls are not all recorded.
pub const UNRECORDED: &str = "none recorded: a call the index could not resolve may be missing";

fn file_of(id: &str) -> &str {
    &id[..id.find('#').unwrap_or(id.len())]
}

pub fn contract(ctx: &NavContext, text: &str) -> Result<Packet> {
    let symbol = resolve_target(ctx.store, ctx.workspace, text)?.symbol;
    let target = display_target(&symbol.id);
    let graph = ctx.graph;
    let mut evidence = vec![symbol_evidence(&symbol.file)];
    let services = ctx.store.list_services()?;
    let service_name =
        |file: &str| service_of(&services, file).map_or(String::new(), |s| s.name.clone());
    let home = service_name(&symbol.file);
    let tests = ctx.workspace.config.tests();

    // callers, transitively and across service links: who depends on it, which entry points and tests reach it
    let callers = graph.traverse(&symbol.id, Direction::Callers, DEFAULT_DEPTH, None, true)?;
    let mut direct: Vec<String> = Vec::new();
    let mut reaching: Vec<String> = Vec::new();
    let mut test_callers: Vec<String> = Vec::new();
    let mut caller_files: BTreeSet<String> = BTreeSet::new();
    let mut caller_services: BTreeSet<String> = BTreeSet::new();
    for r in callers.iter().skip(1) {
        if let Some(v) = &r.via {
            evidence.push(EvidenceSource::new(
                &v.edge.provenance.source,
                v.edge.provenance.confidence,
            ));
        }
        let t = display_target(&r.id);
        let file = file_of(&r.id).to_string();
        if r.depth == 1 {
            direct.push(t.clone());
        }
        if tests.why(&file).is_some() {
            test_callers.push(format!("{t} (depth {})", r.depth));
        }
        for e in graph.entry_points_of(&r.id)? {
            reaching.push(format!(
                "{} {}{}  -> {t} (depth {})",
                e.kind,
                e.detail,
                if e.retryable { " (retryable)" } else { "" },
                r.depth
            ));
        }
        let svc = service_name(&file);
        if svc != home {
            caller_services.insert(svc);
        }
        caller_files.insert(file);
    }
    let own_entries: Vec<String> = graph
        .entry_points_of(&symbol.id)?
        .iter()
        .map(|e| {
            format!(
                "{} {}{}",
                e.kind,
                e.detail,
                if e.retryable { " (retryable)" } else { "" }
            )
        })
        .collect();

    // what it depends on: project callees, external modules, calls the index could not resolve
    let mut callees: Vec<String> = Vec::new();
    let mut external: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut unknown: Vec<String> = Vec::new();
    for e in ctx.store.edges_from(&symbol.id, None)? {
        evidence.push(EvidenceSource::new(
            &e.provenance.source,
            e.provenance.confidence,
        ));
        if e.kind == "calls-route" {
            continue;
        }
        if let Some(rest) = e.to_id.strip_prefix("ext:") {
            if e.kind == "calls" || e.kind == "instantiates" {
                let (module, name) = rest.split_once('#').unwrap_or((rest, ""));
                let names = external.entry(module.to_string()).or_default();
                if !names.iter().any(|n| n == name) {
                    names.push(name.to_string());
                }
            }
        } else if let Some(text) = e.to_id.strip_prefix("unresolved:") {
            unknown.push(format!(
                "call {text} at line {} {}",
                e.provenance.start_line,
                if e.provenance.detail == FUNCTION_VALUE {
                    "goes through a function value"
                } else {
                    "not resolved"
                }
            ));
        }
    }
    let callee_steps = graph.traverse(&symbol.id, Direction::Callees, 1, None, true)?;
    for r in callee_steps.iter().skip(1) {
        let v = r.via.as_ref().expect("a reached symbol has a step");
        callees.push(format!(
            "{}{}",
            display_target(&r.id),
            if v.link {
                format!(
                    " (across {} at line {})",
                    v.edge.kind, v.edge.provenance.start_line
                )
            } else {
                String::new()
            }
        ));
    }

    // effects: its own and those of what it calls, with the path
    let mut effects: Vec<String> = Vec::new();
    let mut non_idempotent = 0;
    for p in graph.transitive_effects(&symbol.id, DEFAULT_DEPTH)? {
        evidence.push(EvidenceSource::new(
            &p.effect.provenance.source,
            p.effect.provenance.confidence,
        ));
        if dynamic_target(&p.effect) {
            unknown.push(format!(
                "{} with a target not read from source in {}",
                effect_text(&p.effect),
                display_target(&p.effect.symbol_id)
            ));
        }
        non_idempotent += usize::from(!p.effect.idempotent);
        effects.push(if p.path.len() == 1 {
            format!("own: {}", effect_text(&p.effect))
        } else {
            format!(
                "{} via {}",
                effect_text(&p.effect),
                p.path[1..]
                    .iter()
                    .map(|x| display_target(x))
                    .collect::<Vec<_>>()
                    .join(" -> ")
            )
        });
    }
    let indexed_tests = ctx
        .store
        .list_files()?
        .iter()
        .filter(|f| tests.why(&f.path).is_some())
        .count();
    let test_lines = if !test_callers.is_empty() {
        capped(test_callers.clone(), "")
    } else if indexed_tests == 0 {
        unknown.push(
            "tests: no indexed file matches testFiles, so whether tests reach it is not known"
                .into(),
        );
        vec!["unknown: no indexed test file".into()]
    } else {
        vec![format!(
            "none of {indexed_tests} indexed test files reach it within {DEFAULT_DEPTH} calls"
        )]
    };

    let mut head = vec![format!(
        "{target}  [{}{}] lines {}-{}{}",
        symbol.kind,
        if symbol.exported { ", exported" } else { "" },
        symbol.range.start_line,
        symbol.range.end_line,
        if home.is_empty() {
            String::new()
        } else {
            format!(", service {home}")
        }
    )];
    if !symbol.signature.is_empty() {
        head.push(format!("signature: {}", symbol.signature));
    }
    if !symbol.decorators.is_empty() {
        head.push(format!("decorators: {}", symbol.decorators.join(", ")));
    }
    head.extend(own_entries.iter().map(|e| format!("entry point: {e}")));
    let impact = format!(
        "{} transitive caller{} in {} file{}{}; {} entry point{} reach it",
        callers.len() - 1,
        if callers.len() == 2 { "" } else { "s" },
        caller_files.len(),
        if caller_files.len() == 1 { "" } else { "s" },
        if caller_services.is_empty() {
            String::new()
        } else {
            format!(
                ", other services {}",
                caller_services
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        },
        reaching.len() + own_entries.len(),
        if reaching.len() + own_entries.len() == 1 {
            ""
        } else {
            "s"
        }
    );
    let external_lines: Vec<String> = external
        .iter()
        .map(|(m, names)| {
            format!(
                "{m}: {}",
                names
                    .iter()
                    .filter(|n| !n.is_empty() && *n != "<module>")
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect();
    let sections = vec![
        Section {
            title: "Symbol".into(),
            lines: head,
            priority: 4,
            essential: true,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        },
        Section {
            title: "Impact".into(),
            lines: vec![impact.clone()],
            priority: 3,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        },
        Section {
            title: format!(
                "Effects ({}, {non_idempotent} not idempotent)",
                effects.len()
            ),
            lines: capped(
                effects.clone(),
                "none: no effect is indexed in it or what it calls",
            ),
            priority: 2,
            ..Section::default()
        }
        .claim(claims::effects(graph, &symbol.id)?),
        Section {
            title: format!("Entry points reaching it ({})", reaching.len()),
            lines: capped(
                reaching.clone(),
                if own_entries.is_empty() {
                    "none indexed"
                } else {
                    "none besides its own"
                },
            ),
            priority: 2,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        },
        Section {
            title: format!("Direct callers ({})", direct.len()),
            lines: capped(direct.clone(), "none indexed"),
            priority: 1,
            ..Section::default()
        }
        .claim(claims::callers(graph, &symbol, &callers)?),
        Section {
            title: format!("Calls ({})", callees.len()),
            lines: capped(callees.clone(), "no project symbol"),
            priority: 1,
            ..Section::default()
        }
        .claim(claims::callees(
            graph,
            &callee_steps,
            1,
            callees.len() + external.len(),
        )?),
        Section {
            title: format!("External modules ({})", external.len()),
            lines: capped(external_lines, "none"),
            priority: 0,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        },
        Section {
            title: if test_callers.is_empty() {
                "Tests (0)".into()
            } else {
                format!("Tests ({}): {REACH_NOTE}", test_callers.len())
            },
            lines: test_lines,
            priority: 1,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        },
        Section {
            title: format!("Unknown ({})", unknown.len()),
            lines: capped(
                unknown.clone(),
                if records_unresolved(language_of(&symbol.file)) {
                    "none: every call and effect target above resolved"
                } else {
                    UNRECORDED
                },
            ),
            priority: 2,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        },
    ];
    let mut next = vec![NextStep::new(
        "context",
        vec![("target", st(target.clone()))],
    )];
    if direct.len() < callers.len() - 1 {
        next.push(NextStep::new(
            "callers",
            vec![
                ("target", st(target.clone())),
                ("depth", Value::Number(3.0)),
            ],
        ));
    }
    if !effects.is_empty() {
        next.push(NextStep::new(
            "slice",
            vec![
                ("target", st(target.clone())),
                ("mode", st("forward")),
                ("effects", Value::Bool(true)),
            ],
        ));
    }
    if !home.is_empty() {
        let dir = services
            .iter()
            .find(|s| s.name == home)
            .map_or("", |s| s.dir.trim_end_matches('/'));
        next.push(NextStep::new(
            "surface",
            if dir.is_empty() {
                vec![]
            } else {
                vec![("scope", st(dir))]
            },
        ));
    }
    let mut tests_data = vec![
        (
            "reaching",
            capped_data(test_callers.iter().map(|x| st(x.clone())).collect()),
        ),
        ("indexedTestFiles", Value::Number(indexed_tests as f64)),
    ];
    if !test_callers.is_empty() {
        tests_data.push(("note", st(REACH_NOTE)));
    }
    Ok(Packet {
        title: format!("contract of {target}"),
        sections,
        evidence,
        caveats: vec![
            STATIC_CAVEAT.into(),
            "findings are not evaluated here: skim check rates them; unknown lists what the index points to but could not resolve".into(),
        ],
        next,
        data: obj(vec![
            ("target", st(target)),
            ("symbol", symbol.to_js()),
            ("service", st(home)),
            ("entryPoints", strs(&own_entries)),
            ("reachedFrom", capped_data(reaching.iter().map(|x| st(x.clone())).collect())),
            ("impact", obj(vec![
                ("transitiveCallers", Value::Number((callers.len() - 1) as f64)),
                ("files", Value::Number(caller_files.len() as f64)),
                ("otherServices", strs(&caller_services.into_iter().collect::<Vec<_>>())),
            ])),
            ("callers", capped_data(direct.iter().map(|x| st(x.clone())).collect())),
            ("calls", capped_data(callees.iter().map(|x| st(x.clone())).collect())),
            ("external", capped_data(external.iter().map(|(m, n)| obj(vec![("module", st(m.clone())), ("names", strs(n))])).collect())),
            ("effects", capped_data(effects.iter().map(|x| st(x.clone())).collect())),
            ("nonIdempotentEffects", Value::Number(non_idempotent as f64)),
            ("tests", obj(tests_data)),
            ("unknown", capped_data(unknown.iter().map(|x| st(x.clone())).collect())),
        ]),
    })
}
