//! aider-style repo map: files ranked by PageRank over the references between them, each with the signatures of its
//! most referenced symbols, filled in rank order until a token budget is used (src/nav/map.ts).

use std::collections::{BTreeMap, HashMap, HashSet};

use super::context::NavContext;
use crate::blast::git::{path_map, untracked_files};
use crate::error::{Result, target};
use crate::git::{GitError, git, repo_of};
use crate::js::{self, Value};
use crate::lang::occurrences::is_ref_language;
use crate::output::packet::{
    EvidenceSource, NextStep, Packet, Section, Surface, estimate_tokens, obj, render_text,
};
use crate::slice::target::{display_target, normalize_file, resolve_target};

pub const DEFAULT_MAP_BUDGET: usize = 1024;
/// Below the usual 0.85: shorter walks keep a focused map on the focus and its direct neighbors.
const DAMPING: f64 = 0.7;
const ITERATIONS: usize = 50;
const SYMBOLS_PER_FILE: usize = 8;
/// Edges that stand for one use of a symbol, for languages without reference facts.
const USE_EDGES: &[&str] = &["calls", "instantiates", "references", "reads"];

struct MapSymbol {
    target: String,
    kind: String,
    signature: String,
    /// Rank-weighted references from other files.
    score: f64,
}

struct MapFile {
    file: String,
    rank: f64,
    symbols: Vec<MapSymbol>,
}

fn file_of_id(id: &str) -> Option<&str> {
    if id.starts_with("ext:") || id.starts_with("unresolved:") {
        return None;
    }
    id.find('#').map(|i| &id[..i])
}

/// Rank rounded for comparisons, so files equal up to float noise tie and fall back to their path.
fn rounded(x: f64) -> f64 {
    js::math_round(x * 1e12) / 1e12
}

/// Working-tree changes (staged, unstaged and untracked) as logical paths; empty outside git or without a HEAD.
fn changed_files(ctx: &NavContext) -> Result<Vec<String>> {
    let attempt = || -> std::result::Result<Vec<String>, GitError> {
        let repo = repo_of(&ctx.workspace.root)?;
        let paths = path_map(ctx.workspace, &repo);
        let mut args = vec![
            "-c",
            "core.quotepath=off",
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "HEAD",
        ];
        args.extend(paths.scope());
        let mut out: Vec<String> = git(&repo.top, &args)?
            .split('\0')
            .filter(|f| !f.is_empty())
            .filter_map(|f| paths.to_logical(f))
            .collect();
        out.extend(untracked_files(&repo, &paths)?);
        let mut set: Vec<String> = out
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        js::sort_strings(&mut set);
        Ok(set)
    };
    match attempt() {
        Ok(v) => Ok(v),
        Err(GitError::Failed(_)) => Ok(vec![]),
        Err(e) => Err(e.into()),
    }
}

/// Deterministic personalized PageRank: fixed damping and iteration count; dangling rank goes to the personalization.
fn page_rank(
    nodes: &[String],
    out: &HashMap<String, BTreeMap<String, f64>>,
    personal: &HashMap<String, f64>,
) -> HashMap<String, f64> {
    let index: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    let p: Vec<f64> = nodes
        .iter()
        .map(|n| personal.get(n).copied().unwrap_or(0.0))
        .collect();
    let adj: Vec<(f64, Vec<(usize, f64)>)> = nodes
        .iter()
        .map(|n| {
            let mut targets: Vec<(&String, &f64)> =
                out.get(n).map(|m| m.iter().collect()).unwrap_or_default();
            targets.sort_by(|a, b| js::cmp_utf16(a.0, b.0));
            let total = targets.iter().fold(0.0, |s, (_, w)| s + **w);
            (
                total,
                targets
                    .into_iter()
                    .map(|(t, w)| (index[t.as_str()], *w))
                    .collect(),
            )
        })
        .collect();
    let mut rank = p.clone();
    for _ in 0..ITERATIONS {
        let mut next: Vec<f64> = p.iter().map(|x| (1.0 - DAMPING) * x).collect();
        let mut dangling = 0.0;
        for (i, a) in adj.iter().enumerate() {
            if a.0 == 0.0 {
                dangling += rank[i];
                continue;
            }
            for (to, w) in &a.1 {
                next[*to] += (DAMPING * rank[i] * w) / a.0;
            }
        }
        for i in 0..nodes.len() {
            next[i] += DAMPING * dangling * p[i];
        }
        rank = next;
    }
    nodes.iter().cloned().zip(rank).collect()
}

fn files_js(files: &[MapFile]) -> Value {
    Value::Array(
        files
            .iter()
            .map(|f| {
                obj(vec![
                    ("file", Value::str(f.file.clone())),
                    ("rank", Value::Number(f.rank)),
                    (
                        "symbols",
                        Value::Array(
                            f.symbols
                                .iter()
                                .map(|s| {
                                    obj(vec![
                                        ("target", Value::str(s.target.clone())),
                                        ("kind", Value::str(s.kind.clone())),
                                        ("signature", Value::str(s.signature.clone())),
                                        ("score", Value::Number(s.score)),
                                    ])
                                })
                                .collect(),
                        ),
                    ),
                ])
            })
            .collect(),
    )
}

pub fn repo_map(ctx: &NavContext, focus_text: Option<&str>, budget: usize) -> Result<Packet> {
    let store = ctx.store;
    let language: HashMap<String, String> = store
        .list_files()?
        .into_iter()
        .map(|f| (f.path, f.language))
        .collect();
    let symbols = store.list_symbols(None)?;
    let mut nodes: Vec<String> = symbols
        .iter()
        .filter(|s| s.kind == "module")
        .map(|s| s.file.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    js::sort_strings(&mut nodes);
    let is_node: HashSet<&str> = nodes.iter().map(|s| s.as_str()).collect();
    let has_refs = |file: &str| {
        let name = language.get(file).map(|s| s.as_str()).unwrap_or("");
        name == "typescript" || name == "javascript" || is_ref_language(name)
    };

    // facts between files: per (from, to) the count and summed confidence; per symbol the files that use it
    let mut pairs: Vec<((String, String), (f64, f64))> = Vec::new();
    let mut pair_idx: HashMap<(String, String), usize> = HashMap::new();
    let mut users: HashMap<String, Vec<(String, f64)>> = HashMap::new();
    let mut sources: BTreeMap<String, f64> = BTreeMap::new();
    let mut add_use = |from: &str, to_id: &str, source: &str, confidence: f64, symbol_use: bool| {
        let Some(to) = file_of_id(to_id) else { return };
        if to == from || !is_node.contains(from) || !is_node.contains(to) {
            return;
        }
        let key = (from.to_string(), to.to_string());
        let i = *pair_idx.entry(key.clone()).or_insert_with(|| {
            pairs.push((key, (0.0, 0.0)));
            pairs.len() - 1
        });
        pairs[i].1.0 += 1.0;
        pairs[i].1.1 += confidence;
        let m = sources.entry(source.to_string()).or_insert(1.0);
        *m = m.min(confidence);
        if symbol_use {
            let u = users.entry(to_id.to_string()).or_default();
            match u.iter_mut().find(|x| x.0 == from) {
                Some(x) => x.1 += confidence,
                None => u.push((from.to_string(), confidence)),
            }
        }
    };
    for r in store.list_refs()? {
        if r.kind != "import" {
            add_use(
                &r.provenance.file,
                &r.to_id,
                &r.provenance.source,
                r.provenance.confidence,
                true,
            );
        }
    }
    for e in store.list_edges(None)? {
        if e.kind == "imports" {
            add_use(
                &e.provenance.file,
                &e.to_id,
                &e.provenance.source,
                e.provenance.confidence,
                false,
            );
        } else if USE_EDGES.contains(&e.kind.as_str()) && !has_refs(&e.provenance.file) {
            add_use(
                &e.provenance.file,
                &e.to_id,
                &e.provenance.source,
                e.provenance.confidence,
                true,
            );
        }
    }
    let mut out: HashMap<String, BTreeMap<String, f64>> = HashMap::new();
    for ((a, b), (n, conf)) in &pairs {
        let w = n.sqrt() * (conf / n);
        // both ways: a file is relevant to the files it uses and to the files that use it
        *out.entry(a.clone())
            .or_default()
            .entry(b.clone())
            .or_insert(0.0) += w;
        *out.entry(b.clone())
            .or_default()
            .entry(a.clone())
            .or_insert(0.0) += w;
    }

    // personalization: the focus targets, else the changed files, else uniform
    let focus: Vec<String> = match focus_text {
        None => vec![],
        Some(t) => t
            .split(',')
            .map(|x| js::trim(x).to_string())
            .filter(|x| !x.is_empty())
            .collect(),
    };
    let mut focus_files: Vec<String> = Vec::new();
    let mut focus_symbols: HashSet<String> = HashSet::new();
    for t in &focus {
        if t.contains(':') {
            let s = resolve_target(store, ctx.workspace, t)?.symbol;
            if !focus_files.contains(&s.file) {
                focus_files.push(s.file.clone());
            }
            if s.kind != "module" {
                focus_symbols.insert(s.id.clone());
            }
        } else {
            let f = normalize_file(t, ctx.workspace);
            if !is_node.contains(f.as_str()) {
                return target(format!("\"{f}\" is not an indexed source file"));
            }
            if !focus_files.contains(&f) {
                focus_files.push(f);
            }
        }
    }
    let changed: Vec<String> = if !focus_files.is_empty() {
        vec![]
    } else {
        changed_files(ctx)?
            .into_iter()
            .filter(|f| is_node.contains(f.as_str()))
            .collect()
    };
    let seeds: &Vec<String> = if !focus_files.is_empty() {
        &focus_files
    } else {
        &changed
    };
    let personalization = if !focus_files.is_empty() {
        "focus"
    } else if !changed.is_empty() {
        "changed"
    } else {
        "none"
    };
    let seed_list: &[String] = if seeds.is_empty() { &nodes } else { seeds };
    let personal: HashMap<String, f64> = seed_list
        .iter()
        .map(|f| (f.clone(), 1.0 / seed_list.len() as f64))
        .collect();
    let rank = if nodes.is_empty() {
        HashMap::new()
    } else {
        page_rank(&nodes, &out, &personal)
    };
    let mut ranked: Vec<&String> = nodes.iter().collect();
    ranked.sort_by(|a, b| {
        let d = rounded(rank[*b]) - rounded(rank[*a]);
        if d < 0.0 {
            std::cmp::Ordering::Less
        } else if d > 0.0 {
            std::cmp::Ordering::Greater
        } else {
            js::cmp_utf16(a, b)
        }
    });

    // symbols of a file: focus symbols, then by rank-weighted uses from other files, exported ones, source order
    let mut own_symbols: HashMap<&str, Vec<&crate::model::SymbolFact>> = HashMap::new();
    for s in &symbols {
        if s.kind != "module" {
            own_symbols.entry(s.file.as_str()).or_default().push(s);
        }
    }
    let symbols_of = |file: &str| -> Vec<MapSymbol> {
        let mut scored: Vec<(&crate::model::SymbolFact, f64)> = own_symbols
            .get(file)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
            .iter()
            .map(|s| {
                (
                    *s,
                    users
                        .get(&s.id)
                        .map_or(0.0, |u| u.iter().fold(0.0, |sum, (f, c)| sum + c * rank[f])),
                )
            })
            .filter(|(s, score)| *score > 0.0 || s.exported || focus_symbols.contains(&s.id))
            .collect();
        scored.sort_by(|a, b| {
            let fa = focus_symbols.contains(&a.0.id) as i32;
            let fb = focus_symbols.contains(&b.0.id) as i32;
            fb.cmp(&fa)
                .then_with(|| {
                    rounded(b.1)
                        .partial_cmp(&rounded(a.1))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| (b.0.exported as i32).cmp(&(a.0.exported as i32)))
                .then_with(|| a.0.range.start_line.cmp(&b.0.range.start_line))
                .then_with(|| js::cmp_utf16(&a.0.id, &b.0.id))
        });
        scored
            .into_iter()
            .take(SYMBOLS_PER_FILE)
            .map(|(s, score)| MapSymbol {
                target: display_target(&s.id),
                kind: s.kind.clone(),
                signature: s.signature.clone(),
                score: rounded(score),
            })
            .collect()
    };

    let evidence: Vec<EvidenceSource> = sources
        .iter()
        .map(|(s, c)| EvidenceSource::new(s, *c))
        .collect();
    let focus_desc = match personalization {
        "focus" => format!("the focus: {}", focus_files.join(", ")),
        "changed" => format!("the {} changed files of the working tree", changed.len()),
        _ => "every file equally (no focus and no working-tree changes)".to_string(),
    };
    let caveats = vec![format!(
        "files ranked by PageRank over references between files in both directions (damping {}, {ITERATIONS} iterations), personalized toward {focus_desc}; relevance, not quality",
        js::number_to_string(DAMPING)
    )];
    let omission = |n: usize| {
        format!(
            "{n} lower-ranked files left out by the budget of {budget} tokens; raise --budget or narrow with --focus"
        )
    };
    let mut packet = Packet {
        title: format!("repo map: {} files ranked", nodes.len()),
        sections: vec![],
        evidence,
        caveats,
        next: vec![],
        data: Value::Null,
    };
    // room for the omission caveat is reserved while filling: its final text is never longer than this one
    packet.caveats.push(omission(ranked.len()));
    let mut files: Vec<MapFile> = Vec::new();
    let build_data = |files: &[MapFile], omitted: usize| {
        obj(vec![
            (
                "focus",
                Value::Array(focus.iter().cloned().map(Value::String).collect()),
            ),
            ("personalization", Value::str(personalization)),
            ("budget", Value::Number(budget as f64)),
            ("files", files_js(files)),
            ("omitted", Value::Number(omitted as f64)),
        ])
    };
    let sync = |packet: &mut Packet, files: &[MapFile]| {
        packet.data = build_data(files, 0);
        let top = files.first();
        let sym = top.and_then(|t| t.symbols.first());
        packet.next = Vec::new();
        if let Some(s) = sym {
            packet.next.push(NextStep::new(
                "context",
                vec![("target", Value::str(s.target.clone()))],
            ));
            packet.next.push(NextStep::new(
                "refs",
                vec![("target", Value::str(s.target.clone()))],
            ));
        }
        if let Some(t) = top {
            packet.next.push(NextStep::new(
                "outline",
                vec![("file", Value::str(t.file.clone()))],
            ));
        }
    };
    let fits = |packet: &Packet| {
        estimate_tokens(&render_text(packet, Surface::Cli, None))
            .max(estimate_tokens(&render_text(packet, Surface::Mcp, None)))
            <= budget
    };
    for file in ranked {
        let entry_rank = rounded(rank[file]);
        files.push(MapFile {
            file: file.clone(),
            rank: entry_rank,
            symbols: vec![],
        });
        packet.sections.push(Section::new(
            format!("{file}  (rank {})", js::to_fixed(entry_rank, 4)),
            vec![],
        ));
        sync(&mut packet, &files);
        if !fits(&packet) {
            files.pop();
            packet.sections.pop();
            sync(&mut packet, &files);
            break;
        }
        for s in symbols_of(file) {
            let line = format!(
                "{}  [{}]{}",
                s.target,
                s.kind,
                if s.signature.is_empty() {
                    String::new()
                } else {
                    format!("  {}", s.signature)
                }
            );
            packet
                .sections
                .last_mut()
                .expect("section")
                .lines
                .push(line);
            files.last_mut().expect("file").symbols.push(s);
            sync(&mut packet, &files);
            if !fits(&packet) {
                packet.sections.last_mut().expect("section").lines.pop();
                files.last_mut().expect("file").symbols.pop();
                sync(&mut packet, &files);
                break;
            }
        }
    }
    let omitted = nodes.len() - files.len();
    packet.data = build_data(&files, omitted);
    packet.caveats.pop();
    if omitted > 0 {
        packet.caveats.push(omission(omitted));
    }
    Ok(packet)
}
