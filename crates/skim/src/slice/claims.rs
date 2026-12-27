//! How far the call graph settles a graph answer (callers, callees, effects, a call path): the gaps the index itself
//! records beside the facts shown, from the same snapshot. A gap is a value read of the symbol (it may be called through
//! the value), a call the index could not resolve, a search cut by its depth, or a service call that matched several
//! routes equally. Confidence never enters: a low-confidence edge is still a fact, and a high one closes no gap.

use std::collections::HashSet;

use super::graph::{CallGraph, Direction, Reached};
use super::slice::DEFAULT_DEPTH;
use super::target::display_target;
use crate::error::Result;
use crate::nav::surface::{dynamic_target, route_text};
use crate::store::Store;
use skim_core::model::{EdgeFact, Provenance, SymbolFact};
use skim_core::output::packet::{Claim, Support};

/// Gaps a reason lists by name; the rest are counted.
const NAMED: usize = 3;

fn claim(gaps: Vec<String>, status: Support) -> Claim {
    let mut seen = HashSet::new();
    let mut gaps: Vec<String> = gaps
        .into_iter()
        .filter(|g| seen.insert(g.clone()))
        .collect();
    let more = gaps.len().saturating_sub(NAMED);
    gaps.truncate(NAMED);
    if more > 0 {
        gaps.push(format!("{more} more"));
    }
    Claim::unless(gaps, status)
}

/// A fact the index places outside the symbol that holds it (another file, or lines past its range): the index does
/// not match the code it was built from, whatever its file hashes say, so the answer is contradicted.
fn misplaced(
    graph: &CallGraph,
    owner: &str,
    what: &str,
    at: &Provenance,
) -> Result<Option<String>> {
    let Some(s) = graph.symbol(owner)? else {
        return Ok(None);
    };
    let inside =
        at.file == s.file && s.range.start_line <= at.start_line && at.end_line <= s.range.end_line;
    Ok((!inside).then(|| {
        format!(
            "the index places {what} of {} at {}:{}, outside it ({}:{}-{}): re-index",
            display_target(owner),
            at.file,
            at.start_line,
            s.file,
            s.range.start_line,
            s.range.end_line
        )
    }))
}

/// The steps of reached whose call the index places outside the calling symbol.
fn misplaced_steps(graph: &CallGraph, reached: &[&Reached]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for r in reached {
        let Some(v) = &r.via else { continue };
        out.extend(misplaced(
            graph,
            &v.edge.from_id,
            "a call",
            &v.edge.provenance,
        )?);
    }
    Ok(out)
}

/// Calls the symbols ids make that the index could not resolve to a declaration.
fn unresolved<'a>(
    graph: &CallGraph,
    ids: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for id in ids {
        for e in graph.unresolved_calls(id)? {
            out.push(format!(
                "call {} in {} at line {} not resolved",
                &e.to_id["unresolved:".len()..],
                display_target(id),
                e.provenance.start_line
            ));
        }
    }
    Ok(out)
}

/// The calls of reached symbols at the depth limit that the search did not follow.
fn cut(graph: &CallGraph, reached: &[Reached], depth: usize, links: bool) -> Result<Vec<String>> {
    let seen: HashSet<&str> = reached.iter().map(|r| r.id.as_str()).collect();
    let mut out = Vec::new();
    for r in reached.iter().filter(|r| r.depth == depth) {
        let past = graph
            .neighbors(&r.id, Direction::Callees, links)?
            .into_iter()
            .filter(|n| !seen.contains(n.id.as_str()))
            .count();
        if past > 0 {
            out.push(format!(
                "the search stopped at depth {depth}: {past} call{} of {} not followed",
                if past == 1 { "" } else { "s" },
                display_target(&r.id)
            ));
        }
    }
    Ok(out)
}

/// A service call on a step that matched other routes as well: the step may go to one of them instead.
fn ties(graph: &CallGraph, reached: &[&Reached]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for r in reached {
        let Some(v) = &r.via else { continue };
        let also = graph.route_ties(&v.edge)?;
        if !also.is_empty() {
            out.push(format!(
                "the call at {}:{} matches {} and {} equally",
                v.edge.provenance.file,
                v.edge.provenance.start_line,
                route_text(&v.edge.to_id),
                also.iter()
                    .map(|k| route_text(k))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    Ok(out)
}

/// The calls that may reach a symbol by their name but are not resolved: how many and the first places.
pub fn maybe(store: &Store, symbol: &SymbolFact) -> Result<Option<String>> {
    let mut calls = store.calls_maybe_to(symbol)?;
    calls.sort_by(|a, b| {
        let at = |e: &EdgeFact| (e.provenance.file.clone(), e.provenance.start_line);
        at(a).cmp(&at(b))
    });
    if calls.is_empty() {
        return Ok(None);
    }
    let mut at: Vec<String> = calls
        .iter()
        .take(NAMED)
        .map(|e| format!("{}:{}", e.provenance.file, e.provenance.start_line))
        .collect();
    if calls.len() > NAMED {
        at.push(format!("{} more", calls.len() - NAMED));
    }
    Ok(Some(format!(
        "{} unresolved call{} named {} may reach it: {}",
        calls.len(),
        if calls.len() == 1 { "" } else { "s" },
        symbol.name,
        at.join(", ")
    )))
}

/// The direct callers of symbol (the depth-1 steps of reached): contradicted when the index records a call the graph
/// lacks, inconclusive (partial beside callers shown) when code reads the function as a value, since calls through
/// the value are not edges, when an unresolved call has its name, or when a service call reaching it also matched other
/// routes.
pub fn callers(graph: &CallGraph, symbol: &SymbolFact, reached: &[Reached]) -> Result<Claim> {
    let direct: Vec<&Reached> = reached.iter().filter(|r| r.depth == 1).collect();
    let wrong = misplaced_steps(graph, &direct)?;
    if !wrong.is_empty() {
        return Ok(claim(wrong, Support::Contradicted));
    }
    let ids: HashSet<&str> = direct.iter().map(|r| r.id.as_str()).collect();
    let mut missed = Vec::new();
    let mut gaps: Vec<String> = maybe(graph.store(), symbol)?.into_iter().collect();
    gaps.extend(ties(graph, &direct)?);
    let callable = matches!(symbol.kind.as_str(), "function" | "method" | "class");
    for r in graph.store().refs_to(&symbol.id)? {
        if ids.contains(r.from_id.as_str()) || r.from_id == symbol.id {
            continue;
        }
        let at = format!("{}:{}", r.provenance.file, r.range.start_line);
        if r.kind == "call" {
            missed.push(format!(
                "the index records a call from {} at {at} that the call graph does not hold",
                display_target(&r.from_id)
            ));
        } else if r.kind == "read" && callable {
            gaps.push(format!(
                "{} reads it as a value at {at}: calls through that value are not in the graph",
                display_target(&r.from_id)
            ));
        }
    }
    Ok(if direct.is_empty() && !missed.is_empty() {
        claim(missed, Support::Contradicted)
    } else {
        missed.extend(gaps);
        claim(
            missed,
            if direct.is_empty() {
                Support::Inconclusive
            } else {
                Support::Partial
            },
        )
    })
}

/// The callees a search reached within depth: partial (inconclusive with none shown) when a symbol whose calls it
/// followed makes calls the index could not resolve, or a service call on the way matched other routes too.
pub fn callees(
    graph: &CallGraph,
    reached: &[Reached],
    depth: usize,
    shown: usize,
) -> Result<Claim> {
    let wrong = misplaced_steps(graph, &reached.iter().collect::<Vec<_>>())?;
    if !wrong.is_empty() {
        return Ok(claim(wrong, Support::Contradicted));
    }
    let mut gaps = unresolved(
        graph,
        reached
            .iter()
            .filter(|r| r.depth < depth)
            .map(|r| r.id.as_str()),
    )?;
    gaps.extend(ties(graph, &reached.iter().collect::<Vec<_>>())?);
    Ok(claim(
        gaps,
        if shown == 0 {
            Support::Inconclusive
        } else {
            Support::Partial
        },
    ))
}

/// The effects of a symbol and what it calls within DEFAULT_DEPTH: partial (inconclusive with none shown) when a call on
/// the way is unresolved, the walk stopped at its depth, or an effect's target is not read from source.
pub fn effects(graph: &CallGraph, symbol: &str) -> Result<Claim> {
    let reached = graph.traverse(symbol, Direction::Callees, DEFAULT_DEPTH, None, false)?;
    let mut gaps = unresolved(graph, reached.iter().map(|r| r.id.as_str()))?;
    gaps.extend(cut(graph, &reached, DEFAULT_DEPTH, false)?);
    let mut wrong = misplaced_steps(graph, &reached.iter().collect::<Vec<_>>())?;
    let mut shown = 0;
    for r in &reached {
        for e in graph.effects_of(&r.id)? {
            shown += 1;
            wrong.extend(misplaced(
                graph,
                &r.id,
                &format!("the {} {}", e.kind, e.operation),
                &e.provenance,
            )?);
            if dynamic_target(&e) {
                gaps.push(format!(
                    "the target of {} {} in {} is not read from source",
                    e.kind,
                    e.operation,
                    display_target(&r.id)
                ));
            }
        }
    }
    if !wrong.is_empty() {
        return Ok(claim(wrong, Support::Contradicted));
    }
    Ok(claim(
        gaps,
        if shown == 0 {
            Support::Inconclusive
        } else {
            Support::Partial
        },
    ))
}

/// A call path search from the start of reached, cut at depth. Found: partial when a service call on the path matched
/// other routes too. Not found: inconclusive when the search stopped at its depth or passed a call it could not
/// resolve, since the path may continue there.
pub fn path(
    graph: &CallGraph,
    reached: &[Reached],
    depth: usize,
    found: Option<&Reached>,
) -> Result<Claim> {
    match found {
        Some(f) => {
            let on: Vec<&Reached> = reached.iter().filter(|r| f.path.contains(&r.id)).collect();
            let wrong = misplaced_steps(graph, &on)?;
            if !wrong.is_empty() {
                return Ok(claim(wrong, Support::Contradicted));
            }
            Ok(claim(ties(graph, &on)?, Support::Partial))
        }
        None => {
            let mut gaps = cut(graph, reached, depth, true)?;
            gaps.extend(unresolved(graph, reached.iter().map(|r| r.id.as_str()))?);
            Ok(claim(gaps, Support::Inconclusive))
        }
    }
}
