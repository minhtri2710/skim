//! Merkle hashes over the import graph (src/index/merkle.ts): per file, the hash of its import SCC.

use std::collections::{BTreeMap, HashMap};

use crate::js;
use crate::model::sha256;

fn sorted(v: &[String]) -> Vec<String> {
    let mut v = v.to_vec();
    js::sort_strings(&mut v);
    v
}

/// Strongly connected components of a graph given as sorted successor lists over node numbers, in dependency-first
/// order (iterative Tarjan); each component's members are sorted.
fn scc_ids(succ: &[Vec<u32>]) -> Vec<Vec<u32>> {
    const NONE: u32 = u32::MAX;
    let n = succ.len();
    let mut index = vec![NONE; n];
    let mut low = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<u32> = Vec::new();
    let mut work: Vec<(u32, usize)> = Vec::new();
    let mut out: Vec<Vec<u32>> = Vec::new();
    let mut next = 0u32;
    for root in 0..n as u32 {
        if index[root as usize] != NONE {
            continue;
        }
        index[root as usize] = next;
        low[root as usize] = next;
        next += 1;
        stack.push(root);
        on_stack[root as usize] = true;
        work.push((root, 0));
        while let Some(&(node, i)) = work.last() {
            let children = &succ[node as usize];
            if i < children.len() {
                work.last_mut().expect("nonempty").1 += 1;
                let child = children[i];
                if index[child as usize] == NONE {
                    index[child as usize] = next;
                    low[child as usize] = next;
                    next += 1;
                    stack.push(child);
                    on_stack[child as usize] = true;
                    work.push((child, 0));
                } else if on_stack[child as usize] {
                    low[node as usize] = low[node as usize].min(index[child as usize]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                low[parent as usize] = low[parent as usize].min(low[node as usize]);
            }
            if low[node as usize] == index[node as usize] {
                let mut members: Vec<u32> = Vec::new();
                loop {
                    let m = stack.pop().expect("node on the stack");
                    on_stack[m as usize] = false;
                    members.push(m);
                    if m == node {
                        break;
                    }
                }
                members.sort_unstable();
                out.push(members);
            }
        }
    }
    out
}

/// Nodes in JS string order, and each node's successors (targets that are nodes) as sorted node numbers. Numbering
/// the sorted nodes makes sorting a list of numbers the same as sorting the names.
fn number(nodes: &[String], edges: impl Fn(&str) -> Vec<String>) -> (Vec<String>, Vec<Vec<u32>>) {
    let names = sorted(nodes);
    let id_of: HashMap<&str, u32> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i as u32))
        .collect();
    let succ = names
        .iter()
        .map(|n| {
            let mut list: Vec<u32> = edges(n)
                .iter()
                .filter_map(|t| id_of.get(t.as_str()).copied())
                .collect();
            list.sort_unstable();
            list
        })
        .collect();
    (names, succ)
}

/// Strongly connected components in dependency-first order (iterative Tarjan over sorted nodes and edges). Edge
/// targets that are not nodes are ignored.
pub fn strongly_connected_components(
    nodes: &[String],
    edges: &HashMap<String, Vec<String>>,
) -> Vec<Vec<String>> {
    let (names, succ) = number(nodes, |n| edges.get(n).cloned().unwrap_or_default());
    scc_ids(&succ)
        .into_iter()
        .map(|c| c.into_iter().map(|m| names[m as usize].clone()).collect())
        .collect()
}

/// Merkle hash per file: sha256(JSON [salt, sorted "path:contentHash" of members, sorted hashes of imported SCCs]).
pub fn merkle_hashes(
    content_hashes: &BTreeMap<String, String>,
    imports: impl Fn(&str) -> Vec<String>,
    salt: &str,
) -> HashMap<String, String> {
    let files: Vec<String> = content_hashes.keys().cloned().collect();
    let (names, succ) = number(&files, imports);
    let mut scc_of = vec![0usize; names.len()];
    let mut hashes: Vec<String> = Vec::new();
    for scc in scc_ids(&succ) {
        let id = hashes.len();
        for &m in &scc {
            scc_of[m as usize] = id;
        }
        let members: Vec<String> = scc
            .iter()
            .map(|&m| {
                format!(
                    "{}:{}",
                    names[m as usize], content_hashes[&names[m as usize]]
                )
            })
            .collect();
        let mut deps: Vec<&String> = Vec::new();
        for &m in &scc {
            for &d in &succ[m as usize] {
                let dep = scc_of[d as usize];
                if dep != id {
                    deps.push(&hashes[dep]);
                }
            }
        }
        deps.sort_unstable();
        deps.dedup();
        let arr = |v: &[String]| {
            format!(
                "[{}]",
                v.iter().map(|s| js::quote(s)).collect::<Vec<_>>().join(",")
            )
        };
        let deps: Vec<String> = deps.into_iter().cloned().collect();
        hashes.push(sha256(&format!(
            "[{},{},{}]",
            js::quote(salt),
            arr(&members),
            arr(&deps)
        )));
    }
    names
        .iter()
        .enumerate()
        .map(|(i, f)| (f.clone(), hashes[scc_of[i]].clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expected values from the reference (src/index/merkle.ts run under bun on the same graph).
    #[test]
    fn hashes_match_reference() {
        let want = crate::js::parse_json(include_str!("../tests/fixtures/merkle.json")).unwrap();
        let w = want.as_object().unwrap();
        let ch: BTreeMap<String, String> = [
            ("a.ts", "1"),
            ("b.ts", "2"),
            ("c.ts", "3"),
            ("d.ts", "4"),
            ("e.ts", "5"),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let imports: HashMap<String, Vec<String>> = [
            ("a.ts", vec!["c.ts", "b.ts"]),
            ("b.ts", vec!["a.ts", "x.ts"]),
            ("c.ts", vec![]),
            ("d.ts", vec!["d.ts", "e.ts"]),
            ("e.ts", vec!["c.ts"]),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.into_iter().map(str::to_string).collect()))
        .collect();
        let got = merkle_hashes(&ch, |n| imports.get(n).cloned().unwrap_or_default(), "salt");
        for (k, v) in w.get("hashes").unwrap().as_object().unwrap().iter() {
            assert_eq!(got[&k], v.as_str().unwrap(), "{k}");
        }
        let edges: HashMap<String, Vec<String>> = imports
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.iter().filter(|d| ch.contains_key(*d)).cloned().collect(),
                )
            })
            .collect();
        let sccs = strongly_connected_components(&ch.keys().cloned().collect::<Vec<_>>(), &edges);
        let sccs_js = crate::js::Value::Array(
            sccs.iter()
                .map(|s| {
                    crate::js::Value::Array(
                        s.iter().map(|x| crate::js::Value::str(x.clone())).collect(),
                    )
                })
                .collect(),
        );
        assert_eq!(sccs_js.to_json(), w.get("sccs").unwrap().to_json());
    }
}
