//! Differential tests of the call graph, targets, queries and slices against the reference
//! (tests/fixtures/graph-ref.json from $S/yp/graphgen.ts over every repository fixture and corpus directory).

use std::path::Path;

use super::graph::{CallGraph, Direction};
use super::query::{neighborhood, search_symbols};
use super::slice::{Slice, SliceEntry, backward_slice, forward_slice};
use super::source::SourceView;
use super::target::{Lines, display_target, resolve_target};
use crate::error::Error;
use crate::tmpdir::TmpDir;
use skim_core::js::{self, Object, Value};
use skim_core::model::sha256;

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_name() == ".skim" {
            continue;
        }
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_dir(&src, &dst);
        } else {
            std::fs::copy(&src, &dst).unwrap();
        }
    }
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<Object>(),
    )
}

fn strs(v: &[String]) -> Value {
    Value::Array(v.iter().map(|s| Value::str(s.clone())).collect())
}

/// got with only the object keys want has: the reference predates the link attribution and path confidence of
/// query hits (covered by tests/contract_surface.rs), and every field it has must still match.
fn reference_keys(got: Value, want: &Value) -> Value {
    match (got, want) {
        (Value::Object(g), Value::Object(w)) => Value::Object(
            g.iter()
                .filter_map(|(k, v)| w.get(&k).map(|wv| (k, reference_keys(v.clone(), wv))))
                .collect(),
        ),
        (Value::Array(g), Value::Array(w)) => Value::Array(
            g.into_iter()
                .enumerate()
                .map(|(i, v)| match w.get(i) {
                    Some(wv) => reference_keys(v, wv),
                    None => v,
                })
                .collect(),
        ),
        (g, _) => g,
    }
}

/// The reference's attempt(): {ok} or {error, target} (target: a TargetError).
fn attempt(r: Result<Value, Error>) -> Value {
    match r {
        Ok(v) => obj(vec![("ok", v)]),
        Err(e) => obj(vec![
            ("error", Value::str(e.to_string())),
            ("target", Value::Bool(matches!(e, Error::Target(_)))),
        ]),
    }
}

/// The symbol id of a slice entry ("<file>:<name>" printed back as "<file>#<name>").
fn slice_id(e: &SliceEntry) -> String {
    format!("{}#{}", e.file, &e.target[e.file.len() + 1..])
}

fn mask_signatures(v: Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.into_iter().map(mask_signatures).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| {
                    (
                        k.clone(),
                        if k == "signature" {
                            Value::str("<signature>")
                        } else {
                            mask_signatures(x.clone())
                        },
                    )
                })
                .collect(),
        ),
        other => other,
    }
}

fn lines_js(l: Option<Lines>) -> Value {
    l.map_or(Value::Null, |l| {
        obj(vec![
            ("start", Value::Number(l.start)),
            ("end", Value::Number(l.end)),
        ])
    })
}

#[test]
fn graph_and_slices_match_reference() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let fixture = js::parse_json(include_str!("../../tests/fixtures/graph-ref.json")).unwrap();
    let mut failures = Vec::new();
    let mut checked = 0;
    let dirs = [
        ("callees", Direction::Callees),
        ("callers", Direction::Callers),
        ("dependents", Direction::Dependents),
    ];
    for (dir, want) in fixture.as_object().unwrap().iter() {
        let _guard = TmpDir::new(&format!("graph-{}", dir.replace('/', "-")));
        let tmp = _guard.to_path_buf();
        copy_dir(&repo.join(&dir), &tmp);
        let ws = crate::workspace::load_workspace(tmp.to_str().unwrap()).unwrap();
        let root = ws.root.clone();
        let store = crate::store::open_database(":memory:").unwrap();
        crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native).unwrap();
        let graph = CallGraph::new(&store);
        let source = SourceView::new(&ws, &store);
        let unroot = |v: Value| js::parse_json(&v.to_json().replace(&root, "<ROOT>")).unwrap();
        let mut check = |what: String, got: Value, want: &Value| {
            let got = unroot(got);
            if got.to_json() != want.to_json() {
                failures.push(format!(
                    "{dir} {what}\n  want {}\n  got  {}",
                    js::slice_utf16(&want.to_json(), 0, 1200),
                    js::slice_utf16(&got.to_json(), 0, 1200)
                ));
            }
        };
        let want = want.as_object().unwrap();
        for s in want.get("symbols").unwrap().as_array().unwrap() {
            let s = s.as_object().unwrap();
            let id = s.get("id").unwrap().as_str().unwrap().to_string();
            checked += 1;
            let nb = s.get("neighbors").unwrap().as_object().unwrap();
            for (name, d) in dirs {
                for links in [false, true] {
                    let key = format!("{name}{}", if links { "+links" } else { "" });
                    let got = graph
                        .neighbors(&id, d, links)
                        .unwrap()
                        .into_iter()
                        .map(|n| {
                            Value::Array(vec![
                                Value::str(n.id),
                                Value::Bool(n.dispatch),
                                Value::Bool(n.link),
                                n.edge.to_js(),
                            ])
                        })
                        .collect();
                    check(
                        format!("{id} neighbors {key}"),
                        Value::Array(got),
                        nb.get(&key).unwrap(),
                    );
                }
                let hood = neighborhood(&graph, &id, d, 3)
                    .unwrap()
                    .iter()
                    .map(|h| h.to_js())
                    .collect();
                let want = s
                    .get("hoods")
                    .unwrap()
                    .as_object()
                    .unwrap()
                    .get(name)
                    .unwrap();
                check(
                    format!("{id} neighborhood {name}"),
                    reference_keys(Value::Array(hood), want),
                    want,
                );
            }
            check(
                format!("{id} bases"),
                strs(&graph.bases_of(&id).unwrap()),
                s.get("bases").unwrap(),
            );
            let effects = graph
                .transitive_effects(&id, 10)
                .unwrap()
                .into_iter()
                .map(|e| {
                    Value::Array(vec![
                        Value::str(e.effect.kind),
                        Value::str(e.effect.operation),
                        Value::str(e.effect.target),
                        strs(&e.path),
                    ])
                })
                .collect();
            check(
                format!("{id} effects"),
                Value::Array(effects),
                s.get("effects").unwrap(),
            );
            let tables = graph
                .tables_used_by(&id)
                .unwrap()
                .into_iter()
                .map(|t| Value::Array(vec![t.edge.to_js(), Value::str(t.table.id)]))
                .collect();
            check(
                format!("{id} tables"),
                Value::Array(tables),
                s.get("tables").unwrap(),
            );
            // signatures are the symbols' own (pinned with their counted printer deltas by index_matches_reference)
            let hash = |x: Slice| {
                for e in &x.entries {
                    assert_eq!(
                        Some(&e.signature),
                        graph
                            .symbol(&slice_id(e))
                            .unwrap()
                            .as_ref()
                            .map(|s| &s.signature)
                    );
                }
                let mut x = x;
                for e in &mut x.entries {
                    e.signature = "<signature>".into();
                }
                Value::str(sha256(&unroot(x.to_js()).to_json()))
            };
            check(
                format!("{id} forward"),
                attempt(forward_slice(&graph, &source, &id, 12, true).map(hash)),
                s.get("forward").unwrap(),
            );
            check(
                format!("{id} backward"),
                attempt(backward_slice(&graph, &source, &id, 12).map(hash)),
                s.get("backward").unwrap(),
            );
            check(
                format!("{id} resolved"),
                attempt(
                    resolve_target(&store, &ws, &display_target(&id))
                        .map(|r| Value::str(r.symbol.id)),
                ),
                s.get("resolved").unwrap(),
            );
            check(
                format!("{id} misspelled"),
                attempt(
                    resolve_target(&store, &ws, &format!("{}x", display_target(&id)))
                        .map(|r| Value::str(r.symbol.id)),
                ),
                s.get("misspelled").unwrap(),
            );
            let sym = graph.symbol(&id).unwrap().unwrap();
            for l in s.get("lines").unwrap().as_array().unwrap() {
                let l = l.as_array().unwrap();
                let text = match &l[0] {
                    Value::Number(n) => js::number_to_string(*n),
                    other => other.as_str().unwrap().to_string(),
                };
                let got = attempt(
                    resolve_target(&store, &ws, &format!("{}:{text}", sym.file))
                        .map(|r| Value::Array(vec![Value::str(r.symbol.id), lines_js(r.lines)])),
                );
                check(format!("{id} lines {text}"), got, &l[1]);
            }
        }
        for e in want.get("errors").unwrap().as_array().unwrap() {
            let e = e.as_array().unwrap();
            let text = e[0].as_str().unwrap().replace("<ROOT>", &root);
            let got = attempt(
                resolve_target(&store, &ws, &text)
                    .map(|r| Value::Array(vec![Value::str(r.symbol.id), lines_js(r.lines)])),
            );
            check(format!("target {}", e[0].as_str().unwrap()), got, &e[1]);
        }
        for q in want.get("search").unwrap().as_array().unwrap() {
            let q = q.as_array().unwrap();
            let (query, scope) = (q[0].as_str().unwrap(), q[1].as_str().unwrap());
            let (hits, total) = search_symbols(&store, query, 3, scope).unwrap();
            // signatures are the stored symbols' own (their printer deltas are counted by index_matches_reference)
            for h in &hits {
                let id = h.target.replacen(':', "#", 1);
                assert_eq!(
                    Some(&h.signature),
                    graph.symbol(&id).unwrap().as_ref().map(|s| &s.signature),
                    "{}",
                    h.target
                );
            }
            let got = Value::Array(vec![
                Value::str(query),
                Value::str(scope),
                obj(vec![
                    (
                        "hits",
                        Value::Array(hits.iter().map(|h| h.to_js()).collect()),
                    ),
                    ("total", Value::Number(total as f64)),
                ]),
                Value::Number(search_symbols(&store, query, 1000, scope).unwrap().1 as f64),
            ]);
            check(
                format!("search {query} in {scope}"),
                mask_signatures(got),
                &mask_signatures(Value::Array(q.to_vec())),
            );
        }
        check(
            "entry points".into(),
            Value::Array(
                graph
                    .all_entry_points()
                    .unwrap()
                    .iter()
                    .map(|e| e.to_js())
                    .collect(),
            ),
            want.get("entries").unwrap(),
        );
        drop(source);
    }
    assert_eq!(checked, 710);
    assert!(
        failures.is_empty(),
        "{} differ:\n{}",
        failures.len(),
        failures
            .iter()
            .take(6)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
