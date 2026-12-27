//! Surgical brief: what to know before changing a symbol, under one token budget.

use crate::error::Result;
use crate::lang::{language_of, records_unresolved};
use crate::nav::contract::UNRECORDED;
use crate::slice::source::{Compiler, SourceView};
use crate::slice::target::{display_target, resolve_target};
use skim_core::js::Value;
use skim_core::output::packet::{Packet, Section, obj};

use super::context::context_of;
use super::{Session, n, nav, num, packet, st};

// ---------------------------------------------------------------- surgical brief

/// What one symbol needs before it is changed, in one budgeted answer: its verified source with the guards kept,
/// callers and callees with how sure each link is, effects, the entry points and tests that reach it, its peers and
/// their norms, the impact of a change, what the index could not resolve and the commands that expand each part. It
/// is assembled from the context (source, guards, claims) and the contract (impact, tests, unknowns) of the symbol and
/// radar restricted to the groups it belongs to; nothing is inferred beyond them, and a budget that cannot keep the
/// required evidence makes the answer insufficient.
pub fn brief(session: &Session, compiler: &Compiler, target_text: &str) -> Result<Packet> {
    use crate::rules::radar::{Inputs, radar};
    let resolved = resolve_target(&session.store, &session.workspace, target_text)?;
    let symbol = resolved.symbol.clone();
    let target = display_target(&symbol.id);
    let ws = &session.workspace;
    let source = SourceView::kept(ws, &session.store, session.generation(), compiler);
    nav!(session, graph, ctx);
    let context = context_of(
        session,
        &graph,
        &symbol,
        resolved.lines.map(|l| (l.start as usize, l.end as usize)),
        &source,
    )?;
    let contract = crate::nav::contract::contract(&ctx, &target)?;
    let tests = ws.config.tests();
    let read = |f: &str| {
        ws.abs_path(f)
            .ok()
            .and_then(|p| crate::fsx::read_utf8(std::path::Path::new(&p)).ok())
    };
    let project = |f: &str| ws.project_of(f).map_or(String::new(), |p| p.name.clone());
    let peers = radar(
        &session.store,
        &graph,
        &ws.config.radar,
        &Inputs {
            scope: &|_| true,
            is_test: &|f| tests.why(f),
            read: &read,
            project: &project,
            source: &source,
            member: Some(&symbol.id),
        },
    )?;

    let by_title = |p: &Packet, prefix: &str| {
        p.sections
            .iter()
            .find(|s| s.title.starts_with(prefix))
            .cloned()
    };
    let field = |p: &Packet, k: &str| {
        p.data
            .as_object()
            .and_then(|o| o.get(k))
            .cloned()
            .unwrap_or(Value::Null)
    };
    // the context's own sections, with their claims, required guard lines and items (re-rooted under "context")
    let mut sections: Vec<Section> = Vec::new();
    // a link's confidence below certainty shown on its line: how sure the index is the call reaches it
    let sure = |data: &Value, item: &skim_core::output::packet::Item| {
        let mut v = data;
        for k in &item.array {
            v = v.as_object().and_then(|o| o.get(k)).unwrap_or(&Value::Null);
        }
        v.as_array()
            .and_then(|a| a.get(item.index))
            .and_then(Value::as_object)
            .and_then(|o| o.get("confidence"))
            .and_then(Value::as_f64)
            .filter(|c| *c < 1.0)
    };
    let mut take = |p: &Packet, prefix: &str, title: &str, priority: i64, root: &str| {
        if let Some(mut s) = by_title(p, prefix) {
            for (line, item) in &s.items {
                if let (Some(l), Some(c)) = (line, sure(&p.data, item))
                    && !s.lines[*l].ends_with(']')
                {
                    s.lines[*l] += &format!(" [confidence {}]", n(c));
                }
            }
            sections.push(Section {
                title: format!("{title}{}", &s.title[prefix.len()..]),
                priority,
                items: s
                    .items
                    .into_iter()
                    .map(|(l, i)| (l, i.under(root)))
                    .collect(),
                ..s
            });
        }
    };
    take(&context, "Symbol", "Target", 6, "context");
    take(&context, "Source", "Source", 5, "context");
    take(&context, "Callers", "Callers", 3, "context");
    take(&context, "Callees", "Callees", 2, "context");
    take(&context, "Effects", "Effects", 3, "context");
    take(&contract, "Entry points", "Entry points", 2, "contract");
    take(&contract, "Tests", "Tests", 3, "contract");
    take(&contract, "Impact", "Impact", 4, "contract");
    // the verified span is the brief's subject: its first line (the signature) is kept under any budget
    if let Some(s) = sections.iter_mut().find(|s| s.title.starts_with("Source"))
        && let Some(c) = s.citations.first()
    {
        let first = s.lines.len() - c.lines.len();
        if !s.required.contains(&first) {
            s.required.push(first);
            s.required.sort_unstable();
        }
    }

    // peers: the groups the symbol is a member of, their norms and what radar says of this member (hypotheses)
    let mine: Vec<_> = peers
        .candidates
        .iter()
        .filter(|c| c.member == symbol.id)
        .collect();
    let mut peer_lines: Vec<String> = Vec::new();
    for c in &mine {
        peer_lines.push(format!(
            "{} {}: {} of {} peers (status: {}; a hypothesis, not a finding)",
            c.kind.name(),
            c.subject,
            c.support,
            c.of,
            c.status.name()
        ));
    }
    for g in &peers.groups {
        peer_lines.push(format!("{}: {} member(s)", g.label, g.n));
        for n in &g.norms {
            peer_lines.push(format!(
                "  norm {} {}: {} of {}",
                n.kind, n.subject, n.support, n.of
            ));
        }
    }
    let mut unknown: Vec<String> = match field(&contract, "unknown") {
        Value::Object(o) => o
            .get("items")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    if peers.groups.is_empty() {
        peer_lines.push(
            "none: it is in no peer group (an entry-point kind or the overrides of one method)"
                .into(),
        );
        unknown.push("conventions: no peer group, so no norm of its peers is known".into());
    } else {
        unknown.extend(
            peers
                .omissions
                .iter()
                .filter(|o| peers.groups.iter().any(|g| o.starts_with(&g.label)))
                .map(|o| format!("peers: {o}")),
        );
    }
    let peer_count = peers.groups.len();
    sections.push(Section {
        title: format!("Peers ({peer_count})"),
        lines: peer_lines,
        priority: 1,
        ..Section::default()
    });
    sections.push(Section {
        title: format!("Unknown ({})", unknown.len()),
        lines: if unknown.is_empty() {
            vec![
                if records_unresolved(language_of(&symbol.file)) {
                    "none: every call, effect and test reach above resolved"
                } else {
                    UNRECORDED
                }
                .into(),
            ]
        } else {
            unknown.clone()
        },
        priority: 2,
        ..Section::default()
    });
    let mut next = context.next.clone();
    next.extend(contract.next.iter().cloned());
    let mut caveats = context.caveats.clone();
    caveats.push(
        "a brief joins the context, the contract and the peers of one symbol: peers are statistical, never findings; unknown lists what the facts do not settle".into(),
    );
    let mut evidence = context.evidence.clone();
    evidence.extend(contract.evidence.iter().cloned());
    let mut p = packet(
        format!("brief of {target}"),
        sections,
        evidence,
        caveats,
        next,
        obj(vec![
            ("kind", st("brief")),
            ("target", st(target)),
            ("context", context.data),
            ("contract", contract.data),
            (
                "peers",
                obj(vec![
                    (
                        "groups",
                        Value::Array(
                            peers
                                .groups
                                .iter()
                                .map(|g| {
                                    obj(vec![
                                        ("label", st(g.label.clone())),
                                        ("members", num(g.n)),
                                        (
                                            "norms",
                                            Value::Array(
                                                g.norms
                                                    .iter()
                                                    .map(|n| {
                                                        obj(vec![
                                                            ("kind", st(n.kind)),
                                                            ("subject", st(n.subject.clone())),
                                                            ("support", num(n.support)),
                                                            ("of", num(n.of)),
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
                    (
                        "candidates",
                        Value::Array(
                            mine.iter()
                                .map(|c| {
                                    obj(vec![
                                        ("kind", st(c.kind.name())),
                                        ("subject", st(c.subject.clone())),
                                        ("support", num(c.support)),
                                        ("of", num(c.of)),
                                        ("status", st(c.status.name())),
                                    ])
                                })
                                .collect(),
                        ),
                    ),
                ]),
            ),
            (
                "unknown",
                Value::Array(unknown.into_iter().map(st).collect()),
            ),
        ]),
    );
    resolved.annotate(&mut p, target_text);
    Ok(p)
}
