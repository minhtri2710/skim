//! Indexed call graph and symbol search against full-scan oracles (test/graph.test.ts).

use std::collections::{BTreeMap, HashSet};

use super::graph::{CallGraph, Direction};
use super::query::{neighborhood, search_symbols};
use super::target::display_target;
use crate::nav::nav_tests::{fixture, indexed};
use crate::store::{Store, StoreError, open_database};
use skim_core::js;
use skim_core::model::{EdgeFact, FileFact, ProjectFact, Provenance, Range, SymbolFact, symbol_id};

const CALL_KINDS: &[&str] = &[
    "calls",
    "instantiates",
    "references",
    "handles-route",
    "consumes-queue",
];

/// One step of the call graph computed from a full scan of the store: the oracle for the indexed lookups.
fn scan_neighbors(store: &Store, id: &str, direction: Direction) -> Vec<(String, bool, EdgeFact)> {
    let symbols: HashSet<String> = store
        .list_symbols(None)
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    let edges = store.list_edges(None).unwrap();
    // symbols reached from start over overrides edges: toward bases (up) or toward implementations (down)
    let closure = |start: &str, up: bool| -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        let mut queue = vec![start.to_string()];
        while !queue.is_empty() {
            let at = queue.remove(0);
            for e in edges.iter().filter(|e| e.kind == "overrides") {
                let next = if up {
                    (e.from_id == at).then(|| e.to_id.clone())
                } else {
                    (e.to_id == at).then(|| e.from_id.clone())
                };
                if let Some(n) = next
                    && !seen.contains(&n)
                {
                    seen.push(n.clone());
                    queue.push(n);
                }
            }
        }
        js::sort_strings(&mut seen);
        seen
    };
    let mut found: BTreeMap<String, (bool, EdgeFact)> = BTreeMap::new();
    let mut add = |to: &str, dispatch: bool, e: &EdgeFact| {
        if to != id && symbols.contains(to) && !found.contains_key(to) {
            found.insert(to.to_string(), (dispatch, e.clone()));
        }
    };
    let is_call = |e: &EdgeFact| CALL_KINDS.contains(&e.kind.as_str());
    if direction == Direction::Callees {
        for e in edges.iter().filter(|e| e.from_id == id && is_call(e)) {
            add(&e.to_id, false, e);
            for imp in closure(&e.to_id, false) {
                add(&imp, true, e);
            }
        }
    } else {
        for e in edges.iter().filter(|e| e.to_id == id && is_call(e)) {
            add(&e.from_id, false, e);
        }
        if direction == Direction::Dependents {
            for e in edges.iter().filter(|e| e.to_id == id && e.kind == "reads") {
                add(&e.from_id, false, e);
            }
        }
        for base in closure(id, true) {
            for e in edges.iter().filter(|e| e.to_id == base && is_call(e)) {
                add(&e.from_id, true, e);
            }
        }
    }
    let mut v: Vec<(String, bool, EdgeFact)> =
        found.into_iter().map(|(k, (d, e))| (k, d, e)).collect();
    v.sort_by(|a, b| js::cmp_utf16(&a.0, &b.0));
    v
}

/// Symbol search computed from a full scan of the store: the oracle for the search index.
fn scan_search(store: &Store, query: &str) -> Vec<String> {
    let q = js::to_lower(query);
    let rank = |s: &SymbolFact| -> Option<u8> {
        let name = js::to_lower(&s.name);
        if name == q {
            Some(0)
        } else if name.starts_with(&q) {
            Some(1)
        } else if js::to_lower(&s.id).contains(&q) {
            Some(2)
        } else {
            None
        }
    };
    let mut v: Vec<(u8, String)> = store
        .list_symbols(None)
        .unwrap()
        .into_iter()
        .filter(|s| s.kind != "module")
        .filter_map(|s| rank(&s).map(|r| (r, s.id)))
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| js::cmp_utf16(&a.1, &b.1)));
    v.into_iter().map(|x| x.1).collect()
}

#[test]
fn every_symbols_neighbors_match_a_full_scan_of_the_facts() {
    for name in ["app", "poly", "typed"] {
        let (_ws, store) = indexed(&fixture(name));
        let graph = CallGraph::new(&store);
        for s in store.list_symbols(None).unwrap() {
            for d in [
                Direction::Callers,
                Direction::Callees,
                Direction::Dependents,
            ] {
                let got: Vec<(String, bool, EdgeFact)> = graph
                    .neighbors(&s.id, d, false)
                    .unwrap()
                    .into_iter()
                    .map(|n| (n.id, n.dispatch, n.edge))
                    .collect();
                assert_eq!(
                    got,
                    scan_neighbors(&store, &s.id, d),
                    "{name} {} {d:?}",
                    s.id
                );
            }
        }
    }
}

fn prov(line: i64) -> Provenance {
    Provenance {
        source: "ast".into(),
        file: "src/a.ts".into(),
        start_line: line,
        end_line: 1,
        confidence: 1.0,
        detail: String::new(),
    }
}

#[test]
fn dispatch_follows_overrides_edges_transitively_in_both_directions() {
    let store = open_database(":memory:").unwrap();
    let file = "src/a.ts";
    let range = Range {
        start_line: 1,
        start_col: 1,
        end_line: 1,
        end_col: 2,
    };
    let ids: Vec<String> = ["Base.run", "Mid.run", "Leaf.run", "main"]
        .iter()
        .map(|q| symbol_id(file, q))
        .collect();
    let (base, mid, leaf, caller) = (
        ids[0].clone(),
        ids[1].clone(),
        ids[2].clone(),
        ids[3].clone(),
    );
    store
        .transaction::<(), StoreError>(|| {
            store.upsert_project(&ProjectFact {
                name: String::new(),
                path: ".".into(),
            })?;
            store.upsert_file(&FileFact {
                path: file.into(),
                project: String::new(),
                language: "typescript".into(),
                content_hash: "c".into(),
                merkle_hash: "m".into(),
                secrets: false,
                concealed: false,
            })?;
            for id in &ids {
                store.upsert_symbols(&[(
                    &SymbolFact {
                        id: id.clone(),
                        kind: "method".into(),
                        name: id[id.find('#').unwrap() + 1..].to_string(),
                        file: file.into(),
                        range,
                        exported: false,
                        signature: String::new(),
                        body_hash: String::new(),
                        decorators: vec![],
                        concealed: String::new(),
                    },
                    "",
                )])?;
            }
            store.upsert_edge(&EdgeFact {
                from_id: caller.clone(),
                to_id: base.clone(),
                kind: "calls".into(),
                dependency_types: None,
                provenance: prov(7),
            })?;
            store.upsert_edge(&EdgeFact {
                from_id: mid.clone(),
                to_id: base.clone(),
                kind: "overrides".into(),
                dependency_types: None,
                provenance: prov(1),
            })?;
            store.upsert_edge(&EdgeFact {
                from_id: leaf.clone(),
                to_id: mid.clone(),
                kind: "overrides".into(),
                dependency_types: None,
                provenance: prov(1),
            })?;
            Ok(())
        })
        .unwrap();
    let graph = CallGraph::new(&store);
    let callees: Vec<(String, bool)> = graph
        .neighbors(&caller, Direction::Callees, false)
        .unwrap()
        .into_iter()
        .map(|n| (n.id, n.dispatch))
        .collect();
    assert_eq!(
        callees,
        [
            (base.clone(), false),
            (leaf.clone(), true),
            (mid.clone(), true)
        ]
    );
    let callers: Vec<(String, bool, i64)> = graph
        .neighbors(&leaf, Direction::Callers, false)
        .unwrap()
        .into_iter()
        .map(|n| (n.id, n.dispatch, n.edge.provenance.start_line))
        .collect();
    assert_eq!(callers, [(caller.clone(), true, 7)]);
    assert_eq!(graph.bases_of(&leaf).unwrap(), [base.clone(), mid.clone()]);
    let hood: Vec<(String, usize, Option<bool>)> =
        neighborhood(&graph, &caller, Direction::Callees, 2)
            .unwrap()
            .into_iter()
            .map(|h| (h.target, h.depth, h.via.map(|v| v.dispatch)))
            .collect();
    assert_eq!(
        hood,
        [
            ("src/a.ts:Base.run".to_string(), 1, Some(false)),
            ("src/a.ts:Leaf.run".to_string(), 1, Some(true)),
            ("src/a.ts:Mid.run".to_string(), 1, Some(true))
        ]
    );
    for id in &ids {
        for d in [Direction::Callers, Direction::Callees] {
            let got: Vec<(String, bool, EdgeFact)> = graph
                .neighbors(id, d, false)
                .unwrap()
                .into_iter()
                .map(|n| (n.id, n.dispatch, n.edge))
                .collect();
            assert_eq!(got, scan_neighbors(&store, id, d));
        }
    }
}

#[test]
fn search_ranks_exact_prefix_and_substring_like_a_full_scan() {
    const MAX: i64 = 9007199254740991;
    for name in ["app", "poly", "typed"] {
        let (_ws, store) = indexed(&fixture(name));
        for q in [
            "save", "SAVE", "order", "notify", "run", "s", "e", "Store", "py/app", ".java#", "#<",
            "a*b", "?", "[", "%", "_", "zzz-none",
        ] {
            let all: Vec<String> = scan_search(&store, q)
                .iter()
                .map(|id| display_target(id))
                .collect();
            let (hits, total) = search_symbols(&store, q, MAX, "").unwrap();
            assert_eq!(
                (
                    hits.iter().map(|h| h.target.clone()).collect::<Vec<_>>(),
                    total
                ),
                (all.clone(), all.len() as i64),
                "{name} {q}"
            );
            let (top, total) = search_symbols(&store, q, 3, "").unwrap();
            assert_eq!(
                (
                    top.iter().map(|h| h.target.clone()).collect::<Vec<_>>(),
                    total
                ),
                (
                    all.iter().take(3).cloned().collect::<Vec<_>>(),
                    all.len() as i64
                ),
                "{name} {q} top"
            );
        }
    }
}

#[test]
fn the_search_index_follows_symbol_updates_and_file_deletion() {
    let store = open_database(":memory:").unwrap();
    let range = Range {
        start_line: 1,
        start_col: 1,
        end_line: 1,
        end_col: 2,
    };
    let sym = |name: &str| SymbolFact {
        id: symbol_id("src/x.ts", "fn"),
        kind: "function".into(),
        name: name.into(),
        file: "src/x.ts".into(),
        range,
        exported: true,
        signature: String::new(),
        body_hash: String::new(),
        decorators: vec![],
        concealed: String::new(),
    };
    store
        .upsert_project(&ProjectFact {
            name: String::new(),
            path: ".".into(),
        })
        .unwrap();
    store
        .upsert_file(&FileFact {
            path: "src/x.ts".into(),
            project: String::new(),
            language: "typescript".into(),
            content_hash: "c".into(),
            merkle_hash: "m".into(),
            secrets: false,
            concealed: false,
        })
        .unwrap();
    store.upsert_symbols(&[(&sym("Alpha"), "")]).unwrap();
    store.upsert_symbols(&[(&sym("Beta"), "")]).unwrap();
    assert!(
        search_symbols(&store, "alpha", 10, "")
            .unwrap()
            .0
            .is_empty()
    );
    assert_eq!(
        search_symbols(&store, "beta", 10, "")
            .unwrap()
            .0
            .iter()
            .map(|h| h.target.clone())
            .collect::<Vec<_>>(),
        ["src/x.ts:fn"]
    );
    store.delete_facts_for_file("src/x.ts").unwrap();
    let (hits, total) = search_symbols(&store, "fn", 10, "").unwrap();
    assert_eq!((hits.len(), total), (0, 0));
    let n: i64 = store
        .db
        .query_row("SELECT count(*) FROM symbol_search", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}
