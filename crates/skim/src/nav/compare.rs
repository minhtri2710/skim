//! Two targets side by side: signature, size, direct callers and callees, transitive effects, entry points
//! (src/nav/compare.ts).

use super::context::{NavContext, symbol_evidence};
use super::outline::effect_text;
use crate::error::Result;
use crate::link::services::service_of;
use crate::slice::graph::Direction;
use crate::slice::query::neighborhood;
use crate::slice::slice::DEFAULT_DEPTH;
use crate::slice::target::{display_target, resolve_target};
use skim_core::js::{self, Value};
use skim_core::output::packet::{EvidenceSource, NextStep, Packet, Section, obj};

struct Side {
    target: String,
    kind: String,
    exported: bool,
    signature: String,
    lines: i64,
    callers: Vec<String>,
    callees: Vec<String>,
    effects: Vec<String>,
    entry_points: Vec<String>,
    /// The service the symbol's file belongs to, and its catalog-info.yaml owner ("" when not declared).
    service: String,
    owner: String,
}

fn strs(v: &[String]) -> Value {
    Value::Array(v.iter().cloned().map(Value::String).collect())
}

impl Side {
    fn to_js(&self) -> Value {
        obj(vec![
            ("target", Value::str(self.target.clone())),
            ("kind", Value::str(self.kind.clone())),
            ("exported", Value::Bool(self.exported)),
            ("signature", Value::str(self.signature.clone())),
            ("lines", Value::Number(self.lines as f64)),
            ("callers", strs(&self.callers)),
            ("callees", strs(&self.callees)),
            ("effects", strs(&self.effects)),
            ("entryPoints", strs(&self.entry_points)),
            ("service", Value::str(self.service.clone())),
            ("owner", Value::str(self.owner.clone())),
        ])
    }
}

fn side(ctx: &NavContext, text: &str, evidence: &mut Vec<EvidenceSource>) -> Result<Side> {
    let symbol = resolve_target(ctx.store, ctx.workspace, text)?.symbol;
    evidence.push(symbol_evidence(&symbol.file));
    let graph = ctx.graph;
    for n in graph
        .neighbors(&symbol.id, Direction::Callers, false)?
        .into_iter()
        .chain(graph.neighbors(&symbol.id, Direction::Callees, false)?)
    {
        evidence.push(EvidenceSource::new(
            &n.edge.provenance.source,
            n.edge.provenance.confidence,
        ));
    }
    let effects = graph.transitive_effects(&symbol.id, DEFAULT_DEPTH)?;
    let services = ctx.store.list_services()?;
    let service = if services.is_empty() {
        None
    } else {
        Some(service_of(&services, &symbol.file)?)
    };
    for e in &effects {
        evidence.push(EvidenceSource::new(
            &e.effect.provenance.source,
            e.effect.provenance.confidence,
        ));
    }
    let mut texts: Vec<String> = effects
        .iter()
        .map(|e| effect_text(&e.effect))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    js::sort_strings(&mut texts);
    Ok(Side {
        target: display_target(&symbol.id),
        kind: symbol.kind.clone(),
        exported: symbol.exported,
        signature: symbol.signature.clone(),
        lines: symbol.range.end_line - symbol.range.start_line + 1,
        callers: neighborhood(graph, &symbol.id, Direction::Callers, 1)?
            .into_iter()
            .map(|h| h.target)
            .collect(),
        callees: neighborhood(graph, &symbol.id, Direction::Callees, 1)?
            .into_iter()
            .map(|h| h.target)
            .collect(),
        effects: texts,
        entry_points: graph
            .entry_points_of(&symbol.id)?
            .iter()
            .map(|e| format!("{} {}", e.kind, e.detail))
            .collect(),
        service: service.map_or(String::new(), |s| s.name.clone()),
        owner: service
            .and_then(|s| s.component.as_ref())
            .map_or(String::new(), |c| c.owner.clone()),
    })
}

fn rows(label: &str, a: &[String], b: &[String]) -> Vec<String> {
    let shared: Vec<&String> = a.iter().filter(|x| b.contains(x)).collect();
    let mut out = vec![format!(
        "{label}: {} vs {}, {} shared",
        a.len(),
        b.len(),
        shared.len()
    )];
    out.extend(shared.iter().map(|x| format!("  = {x}")));
    out.extend(
        a.iter()
            .filter(|x| !shared.contains(x))
            .map(|x| format!("  a {x}")),
    );
    out.extend(
        b.iter()
            .filter(|x| !shared.contains(x))
            .map(|x| format!("  b {x}")),
    );
    out
}

pub fn compare(ctx: &NavContext, a_text: &str, b_text: &str) -> Result<Packet> {
    let mut evidence = Vec::new();
    let a = side(ctx, a_text, &mut evidence)?;
    let b = side(ctx, b_text, &mut evidence)?;
    let shape = |l: &str, s: &Side| {
        vec![
            format!(
                "{l}: {}  [{}{}] {} lines",
                s.target,
                s.kind,
                if s.exported { ", exported" } else { "" },
                s.lines
            ),
            format!(
                "   {}",
                if s.signature.is_empty() {
                    "(no signature)"
                } else {
                    &s.signature
                }
            ),
        ]
    };
    let mut shape_lines = shape("a", &a);
    shape_lines.extend(shape("b", &b));
    if !a.owner.is_empty() || !b.owner.is_empty() {
        let o = |s: &Side| {
            if s.owner.is_empty() {
                "not declared".to_string()
            } else {
                s.owner.clone()
            }
        };
        shape_lines.push(format!(
            "services: a {} (owner {}), b {} (owner {})",
            a.service,
            o(&a),
            b.service,
            o(&b)
        ));
    }
    if a.entry_points.len() + b.entry_points.len() > 0 {
        shape_lines.push(format!(
            "entry points: a [{}] b [{}]",
            a.entry_points.join("; "),
            b.entry_points.join("; ")
        ));
    }
    let sections = vec![
        Section {
            title: "Shape".into(),
            priority: 3,
            lines: shape_lines,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        },
        Section::new("Callers", rows("callers", &a.callers, &b.callers)),
        Section::new("Callees", rows("callees", &a.callees, &b.callees)),
        Section {
            title: "Effects (transitive)".into(),
            priority: 1,
            lines: rows("effects", &a.effects, &b.effects),
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        },
    ];
    let shared = |x: &[String], y: &[String]| -> Vec<String> {
        x.iter().filter(|v| y.contains(v)).cloned().collect()
    };
    let data = obj(vec![
        ("a", a.to_js()),
        ("b", b.to_js()),
        ("sharedCallers", strs(&shared(&a.callers, &b.callers))),
        ("sharedCallees", strs(&shared(&a.callees, &b.callees))),
    ]);
    Ok(Packet {
        title: format!("compare {} with {}", a.target, b.target),
        sections,
        evidence,
        caveats: vec![],
        next: vec![
            NextStep::new("context", vec![("target", Value::str(a.target.clone()))]),
            NextStep::new("context", vec![("target", Value::str(b.target.clone()))]),
            NextStep::new(
                "path",
                vec![
                    ("from", Value::str(a.target.clone())),
                    ("to", Value::str(b.target.clone())),
                ],
            ),
        ],
        data,
    })
}
