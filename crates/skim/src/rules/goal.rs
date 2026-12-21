//! Radar ranked by a goal: the candidates radar found, ordered by how directly they concern what the user is looking
//! for. Offline and static: BM25 over four columns of each candidate (the claim's subject, the member, its context: kind,
//! group and entry points, the rest),
//! the call-graph prior of the member, and the entry points that reach it. Order: the most distinct goal words in the
//! claim or member, then BM25 plus prior (rounded to 0.001, as BM25 over a handful of candidates barely separates
//! them), then radar's own order, so the top k is stable.
//!
//! A candidate is a direct match only when a word of the goal is in its claim's subject (the call, option or effect it
//! is about, without the callee's path) or in its member (name, signature, doc): a word found only in its kind
//! ("missing"), a path, a group label or a peer's source line is an incidental match,
//! listed apart and never ranked. A direct match on a member no indexed entry point reaches within ENTRY_DEPTH callers
//! is listed apart too: without that evidence a missing check there is not an exposure. Entry-point evidence applies
//! only to a project that has entry points: in a library (a workspace project with none indexed) its exported API is
//! the exposure, so a member that is exported, or that an exported symbol reaches within ENTRY_DEPTH callers, ranks.

use std::collections::BTreeSet;

use crate::error::Result;
use crate::rules::radar::Candidate;
use crate::slice::graph::{CallGraph, Direction};
use crate::slice::target::display_target;
use crate::store::Store;
use crate::store::search::{MAX_QUERY_WORDS, query_words, rank_documents, words};
use crate::workspace::Workspace;

/// BM25 weights of the columns: claim, member, context, incidental.
const WEIGHTS: [f64; 4] = [10.0, 5.0, 2.0, 1.0];
pub const COLUMNS: [&str; 4] = ["claim", "member", "context", "incidental"];
/// Callers followed from a member to an entry point.
pub const ENTRY_DEPTH: usize = 3;
/// The longest goal, in characters.
pub const MAX_GOAL_CHARS: usize = 500;

#[derive(Clone, Debug, PartialEq)]
pub struct Ranked<'a> {
    pub candidate: &'a Candidate,
    /// 1-based position in radar's own order.
    pub baseline: usize,
    /// BM25 relevance plus the member's prior, rounded to 0.001.
    pub score: f64,
    /// Distinct goal words in the claim's subject or the member.
    pub direct_words: usize,
    pub prior: f64,
    /// Goal words found in the candidate, and the columns any of them is in.
    pub words: Vec<String>,
    pub columns: Vec<&'static str>,
    /// How an entry point reaches the member (in a library: how its exported API does); None when none does within
    /// ENTRY_DEPTH callers.
    pub entry: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GoalRank<'a> {
    /// The goal words used, and whether more were dropped.
    pub words: Vec<String>,
    pub truncated: bool,
    /// Direct matches reached from an entry point, best first: score, then radar's order.
    pub ranked: Vec<Ranked<'a>>,
    /// Direct matches no entry point reaches, in the same order.
    pub unreached: Vec<Ranked<'a>>,
    /// Matches only in the context or incidental columns, in radar's order.
    pub incidental: Vec<Ranked<'a>>,
    /// Candidates no goal word matches.
    pub unmatched: usize,
    /// Full-text queries run: bounded by the number of goal words, not by the candidates.
    pub queries: usize,
}

/// Why a goal is not one, if it is not.
pub fn check_goal(goal: &str) -> std::result::Result<(), String> {
    if goal.chars().count() > MAX_GOAL_CHARS {
        return Err(format!("--goal is longer than {MAX_GOAL_CHARS} characters"));
    }
    if words(goal).is_empty() {
        return Err("--goal needs at least one word (letters or digits)".into());
    }
    Ok(())
}

/// The words of a claim's subject, and those of the paths in it: "py/auth.py:authorize without a guard" is about
/// authorize and a guard; py and auth are only where authorize lives.
fn subject_words(subject: &str) -> (Vec<String>, Vec<String>) {
    let (mut claim, mut paths) = (Vec::new(), Vec::new());
    for token in subject.split_whitespace() {
        match token.rsplit_once(':') {
            Some((path, name)) if path.contains(['/', '.']) => {
                paths.extend(words(path));
                claim.extend(words(name));
            }
            _ => claim.extend(words(token)),
        }
    }
    (claim, paths)
}

/// How a member is exposed: an entry point that is it or reaches it through the shortest chain of callers, or, in a
/// library (library names its project), an exported symbol that is it or reaches it.
fn entry_of(
    store: &Store,
    graph: &CallGraph,
    member: &str,
    library: Option<&str>,
) -> Result<Option<String>> {
    let describe = |id: &str| -> Result<Option<String>> {
        if library.is_some() {
            return Ok(store
                .get_symbol(id)?
                .filter(|s| s.exported && s.kind != "module")
                .map(|s| format!("exported {} {}", s.kind, display_target(&s.id))));
        }
        Ok(graph.entry_points_of(id)?.first().map(|e| {
            format!("entry point {} {}", e.kind, e.detail)
                .trim()
                .to_string()
        }))
    };
    let lib = |s: String| match library {
        Some(p) => format!(
            "{s} (library {p}: no entry point indexed in it, its exported API is the exposure)"
        ),
        None => s,
    };
    if let Some(e) = describe(member)? {
        return Ok(Some(lib(format!("is {e}"))));
    }
    for r in graph.traverse(member, Direction::Callers, ENTRY_DEPTH, None, false)? {
        if r.depth == 0 {
            continue;
        }
        if let Some(e) = describe(&r.id)? {
            let path: Vec<String> = r.path.iter().rev().map(|p| display_target(p)).collect();
            return Ok(Some(lib(format!(
                "reached from {e} via {}",
                path.join(" -> ")
            ))));
        }
    }
    Ok(None)
}

/// The workspace projects without any indexed entry point, by logical prefix, with their display names.
fn libraries(store: &Store, ws: &Workspace) -> Result<Vec<(String, String)>> {
    let entries = store.list_entry_points()?;
    Ok(ws
        .projects
        .iter()
        .filter(|p| {
            !entries.iter().any(|e| {
                ws.project_of(&e.symbol_id)
                    .is_some_and(|o| o.prefix == p.prefix)
            })
        })
        .map(|p| {
            let name = if p.name.is_empty() {
                "project".to_string()
            } else {
                p.name.clone()
            };
            (p.prefix.clone(), name)
        })
        .collect())
}

/// The candidates (in radar's order) ranked by a goal that passes check_goal.
pub fn rank_by_goal<'a>(
    store: &Store,
    ws: &Workspace,
    graph: &CallGraph,
    candidates: &[&'a Candidate],
    goal: &str,
) -> Result<GoalRank<'a>> {
    let libraries = libraries(store, ws)?;
    let library_of = |member: &str| -> Option<&str> {
        let p = ws.project_of(member)?;
        libraries
            .iter()
            .find(|(prefix, _)| *prefix == p.prefix)
            .map(|(_, name)| name.as_str())
    };
    let mut docs = Vec::with_capacity(candidates.len());
    let mut priors = Vec::with_capacity(candidates.len());
    for c in candidates {
        let (member, prior) = store
            .symbol_words(&c.member)?
            .unwrap_or_else(|| (Default::default(), 0.0));
        let [name, scope, signature, doc] = member;
        let (claim, subject_paths) = subject_words(&c.subject);
        let mut context = words(c.kind.name());
        context.extend(words(&c.group));
        for e in graph.entry_points_of(&c.member)? {
            context.extend(words(&e.kind));
            context.extend(words(&e.detail));
        }
        let mut incidental = vec![scope];
        incidental.extend(subject_paths);
        for e in c.evidence.iter().chain(&c.counterexamples) {
            incidental.extend(words(e));
        }
        docs.push([
            claim.join(" "),
            [name, signature, doc].join(" "),
            context.join(" "),
            incidental.join(" "),
        ]);
        priors.push(prior);
    }
    let (matches, queries) =
        rank_documents(&docs, WEIGHTS, 2, goal).map_err(crate::store::StoreError::from)?;
    let distinct: BTreeSet<String> = words(goal).into_iter().collect();
    let mut out = GoalRank {
        words: query_words(goal),
        truncated: distinct.len() > MAX_QUERY_WORDS,
        ranked: Vec::new(),
        unreached: Vec::new(),
        incidental: Vec::new(),
        unmatched: 0,
        queries,
    };
    for (i, (c, m)) in candidates.iter().zip(matches).enumerate() {
        let Some(m) = m else {
            out.unmatched += 1;
            continue;
        };
        let direct = m.key_words > 0;
        let r = Ranked {
            candidate: c,
            baseline: i + 1,
            score: ((m.score + priors[i]) * 1000.0).round() / 1000.0,
            direct_words: m.key_words,
            prior: priors[i],
            words: m.words,
            columns: (0..4)
                .filter(|&k| m.columns[k])
                .map(|k| COLUMNS[k])
                .collect(),
            entry: if direct {
                entry_of(store, graph, &c.member, library_of(&c.member))?
            } else {
                None
            },
        };
        if !direct {
            out.incidental.push(r);
        } else if r.entry.is_some() {
            out.ranked.push(r);
        } else {
            out.unreached.push(r);
        }
    }
    let order = |a: &Ranked, b: &Ranked| {
        b.direct_words
            .cmp(&a.direct_words)
            .then(b.score.total_cmp(&a.score))
            .then(a.baseline.cmp(&b.baseline))
    };
    out.ranked.sort_by(order);
    out.unreached.sort_by(order);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subject_is_about_its_names_and_its_paths_are_incidental() {
        assert_eq!(
            subject_words("py/auth.py:authorize"),
            (
                vec!["authorize".to_string()],
                vec!["py".into(), "auth".into(), "py".into()]
            )
        );
        assert_eq!(
            subject_words("src/store.ts:save without timeout").0,
            ["save", "without", "timeout"]
        );
        assert_eq!(subject_words("db").0, ["db"]);
        // an external callee has no path: its package is what the call is about
        assert_eq!(
            subject_words("ext:node:fs#readFile").0,
            ["ext", "node", "fs", "read", "file"]
        );
        assert_eq!(
            check_goal(" ?! ").unwrap_err(),
            "--goal needs at least one word (letters or digits)"
        );
        assert!(check_goal(&"é".repeat(MAX_GOAL_CHARS)).is_ok());
    }
}
