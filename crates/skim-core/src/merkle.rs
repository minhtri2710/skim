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

/// A node that stands for a group of files (its name starts with NUL, which no path does) joins the graph so a
/// package of n files that all see each other has n + 1 edges, not n squared. It is in the strongly connected
/// component of the files it connects but not in its hash: the hashes are those of the files with an edge to each
/// other.
pub fn is_group_node(name: &str) -> bool {
    name.starts_with('\0')
}

/// The hashes of every file of an import graph.
pub struct Hashes {
    /// Per file, sha256(JSON [salt, sorted "path:contentHash" of the members of its SCC, sorted merkle hashes of the
    /// SCCs it imports]): changes with the content of anything the file reaches.
    pub merkle: HashMap<String, String>,
    /// Per file, sha256 of its own content hash and the interface hashes of its SCC and of everything it imports:
    /// changes only with its own content and the interface of what it reaches (see interface_hash of the extractor).
    pub facts_key: HashMap<String, String>,
}

/// Merkle hashes and facts keys. Group nodes (see is_group_node) are in content_hashes with any hash, and in the
/// results too.
pub fn merkle_hashes(
    content_hashes: &BTreeMap<String, String>,
    interface_hashes: &BTreeMap<String, String>,
    imports: impl Fn(&str) -> Vec<String>,
    salt: &str,
) -> Hashes {
    let files: Vec<String> = content_hashes.keys().cloned().collect();
    let (names, succ) = number(&files, imports);
    let mut scc_of = vec![0usize; names.len()];
    // per component: its merkle hash, its interface merkle hash, and what its members' facts keys share
    let mut merkle: Vec<String> = Vec::new();
    let mut interface: Vec<String> = Vec::new();
    let mut shared: Vec<String> = Vec::new();
    let arr = |v: &[String]| {
        format!(
            "[{}]",
            v.iter().map(|s| js::quote(s)).collect::<Vec<_>>().join(",")
        )
    };
    for scc in scc_ids(&succ) {
        let id = merkle.len();
        for &m in &scc {
            scc_of[m as usize] = id;
        }
        let members_of = |hashes: &BTreeMap<String, String>| -> Vec<String> {
            scc.iter()
                .filter(|&&m| !is_group_node(&names[m as usize]))
                .map(|&m| format!("{}:{}", names[m as usize], hashes[&names[m as usize]]))
                .collect()
        };
        let (content, shown) = (members_of(content_hashes), members_of(interface_hashes));
        let mut deps: Vec<usize> = Vec::new();
        for &m in &scc {
            for &d in &succ[m as usize] {
                let dep = scc_of[d as usize];
                if dep != id {
                    deps.push(dep);
                }
            }
        }
        let hashes_of = |of: &[String]| -> Vec<String> {
            let mut v: Vec<&String> = deps.iter().map(|&d| &of[d]).collect();
            v.sort_unstable();
            v.dedup();
            v.into_iter().cloned().collect()
        };
        let one = |members: &[String], deps: &[String]| {
            sha256(&format!(
                "[{},{},{}]",
                js::quote(salt),
                arr(members),
                arr(deps)
            ))
        };
        let interface_deps = hashes_of(&interface);
        shared.push(one(&shown, &interface_deps));
        merkle.push(one(&content, &hashes_of(&merkle)));
        interface.push(one(&shown, &interface_deps));
    }
    let per_file = |of: &[String]| -> HashMap<String, String> {
        names
            .iter()
            .enumerate()
            .map(|(i, f)| (f.clone(), of[scc_of[i]].clone()))
            .collect()
    };
    let facts_key = names
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let own = format!("{f}:{}", content_hashes[f]);
            (
                f.clone(),
                sha256(&format!(
                    "[{},{}]",
                    js::quote(&shared[scc_of[i]]),
                    js::quote(&own)
                )),
            )
        })
        .collect();
    Hashes {
        merkle: per_file(&merkle),
        facts_key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A group node in place of the edges between the files it connects hashes every file as the edges would.
    #[test]
    fn group_nodes_hash_as_edges() {
        let ch: BTreeMap<String, String> = ["a", "b", "c", "x", "\0g"]
            .iter()
            .enumerate()
            .map(|(i, n)| (n.to_string(), i.to_string()))
            .collect();
        let mut plain = ch.clone();
        plain.remove("\0g");
        let list = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // a, b see each other; c sees both without being seen; x imports a
        let with_group = |n: &str| match n {
            "\0g" => list(&["a", "b"]),
            "a" | "b" => list(&["\0g"]),
            "c" => list(&["\0g", "x"]),
            "x" => list(&["a"]),
            _ => vec![],
        };
        let direct = |n: &str| match n {
            "a" => list(&["b"]),
            "b" => list(&["a"]),
            "c" => list(&["a", "b", "x"]),
            "x" => list(&["a"]),
            _ => vec![],
        };
        let (g, d) = (
            merkle_hashes(&ch, &ch, with_group, "s"),
            merkle_hashes(&plain, &plain, direct, "s"),
        );
        for (f, h) in &d.merkle {
            assert_eq!(&g.merkle[f], h, "{f}");
        }
        for (f, h) in &d.facts_key {
            assert_eq!(&g.facts_key[f], h, "{f}");
        }
    }

    /// A change that leaves a file's interface alone changes its own facts key and the Merkle hashes of what reaches
    /// it, and no other facts key; a change of the interface changes the facts key of everything that reaches it.
    #[test]
    fn facts_keys_follow_interfaces() {
        let names = ["a", "b", "c", "d"];
        // a imports b imports c; d imports nothing
        let imports = |n: &str| match n {
            "a" => vec!["b".to_string()],
            "b" => vec!["c".to_string()],
            _ => vec![],
        };
        let map = |v: [&str; 4]| -> BTreeMap<String, String> {
            names
                .iter()
                .zip(v)
                .map(|(n, h)| (n.to_string(), h.to_string()))
                .collect()
        };
        let base = merkle_hashes(
            &map(["1", "2", "3", "4"]),
            &map(["i1", "i2", "i3", "i4"]),
            imports,
            "s",
        );
        let body = merkle_hashes(
            &map(["1", "2", "3x", "4"]),
            &map(["i1", "i2", "i3", "i4"]),
            imports,
            "s",
        );
        let signature = merkle_hashes(
            &map(["1", "2", "3x", "4"]),
            &map(["i1", "i2", "i3x", "i4"]),
            imports,
            "s",
        );
        let changed =
            |a: &Hashes, b: &Hashes, of: fn(&Hashes) -> &HashMap<String, String>| -> Vec<&str> {
                names
                    .iter()
                    .copied()
                    .filter(|n| of(a)[*n] != of(b)[*n])
                    .collect()
            };
        assert_eq!(changed(&base, &body, |h| &h.facts_key), ["c"]);
        assert_eq!(changed(&base, &body, |h| &h.merkle), ["a", "b", "c"]);
        assert_eq!(
            changed(&base, &signature, |h| &h.facts_key),
            ["a", "b", "c"]
        );
    }

    /// Files of an import cycle see each other's interfaces, not each other's bodies.
    #[test]
    fn a_body_edit_in_a_cycle_moves_one_facts_key() {
        let map = |v: [&str; 3]| -> BTreeMap<String, String> {
            ["a", "b", "c"]
                .iter()
                .zip(v)
                .map(|(n, h)| (n.to_string(), h.to_string()))
                .collect()
        };
        let imports = |n: &str| match n {
            "a" => vec!["b".to_string()],
            "b" => vec!["a".to_string()],
            "c" => vec!["a".to_string()],
            _ => vec![],
        };
        let shown = map(["i1", "i2", "i3"]);
        let base = merkle_hashes(&map(["1", "2", "3"]), &shown, imports, "s");
        let body = merkle_hashes(&map(["1x", "2", "3"]), &shown, imports, "s");
        let moved: Vec<&str> = ["a", "b", "c"]
            .into_iter()
            .filter(|n| base.facts_key[*n] != body.facts_key[*n])
            .collect();
        assert_eq!(moved, ["a"]);
    }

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
        let got = merkle_hashes(
            &ch,
            &ch,
            |n| imports.get(n).cloned().unwrap_or_default(),
            "salt",
        )
        .merkle;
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
