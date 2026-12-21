//! Module and service graph layout and SVG (src/report/layout.ts). The page embeds the JavaScript source of the same
//! functions (layout_js.rs) so the focus filter lays out a neighborhood with equivalent code.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use skim_core::js::{self, cmp_utf16, number_to_string as n2s};

#[derive(Clone)]
pub struct GNode {
    pub id: String,
    pub label: String,
}

#[derive(Clone)]
pub struct GEdge {
    pub from: String,
    pub to: String,
}

#[derive(Clone, Default)]
pub struct Graph {
    pub nodes: Vec<GNode>,
    pub edges: Vec<GEdge>,
}

pub struct View {
    pub nodes: Vec<GNode>,
    pub edges: Vec<GEdge>,
    /// Nodes before the cap.
    pub total: usize,
}

pub struct LayoutNode {
    pub id: String,
    pub label: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
}

pub struct LayoutEdge {
    pub from: String,
    pub to: String,
    pub d: String,
    pub back: bool,
}

pub struct Layout {
    pub nodes: Vec<LayoutNode>,
    pub edges: Vec<LayoutEdge>,
    pub width: f64,
    pub height: f64,
}

/// The nodes to draw: within depth hops of focus (both directions) when focus is set, else all; above max nodes,
/// the max highest-degree ones (ties by id), always keeping the focus.
pub fn view_graph(all: &Graph, focus: Option<&str>, depth: usize, max: usize) -> View {
    let mut keep: HashSet<String> = all.nodes.iter().map(|n| n.id.clone()).collect();
    if let Some(focus) = focus {
        let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
        for e in &all.edges {
            adj.entry(&e.from).or_default().push(&e.to);
            adj.entry(&e.to).or_default().push(&e.from);
        }
        keep = HashSet::from([focus.to_string()]);
        let mut frontier = vec![focus.to_string()];
        let mut d = 0;
        while d < depth && !frontier.is_empty() {
            let mut next = Vec::new();
            for n in &frontier {
                for m in adj.get(n.as_str()).into_iter().flatten() {
                    if keep.insert((*m).to_string()) {
                        next.push((*m).to_string());
                    }
                }
            }
            frontier = next;
            d += 1;
        }
    }
    let total = keep.len();
    if keep.len() > max {
        let mut degree: HashMap<&str, usize> = HashMap::new();
        for e in &all.edges {
            if keep.contains(&e.from) && keep.contains(&e.to) {
                *degree.entry(&e.from).or_default() += 1;
                *degree.entry(&e.to).or_default() += 1;
            }
        }
        let mut ranked: Vec<&String> = keep.iter().collect();
        ranked.sort_by(|a, b| {
            let rank = |x: &String| i32::from(Some(x.as_str()) != focus);
            rank(a)
                .cmp(&rank(b))
                .then_with(|| {
                    degree
                        .get(b.as_str())
                        .unwrap_or(&0)
                        .cmp(degree.get(a.as_str()).unwrap_or(&0))
                })
                .then_with(|| cmp_utf16(a, b))
        });
        keep = ranked.into_iter().take(max).cloned().collect();
    }
    View {
        nodes: all
            .nodes
            .iter()
            .filter(|n| keep.contains(&n.id))
            .cloned()
            .collect(),
        edges: all
            .edges
            .iter()
            .filter(|e| keep.contains(&e.from) && keep.contains(&e.to) && e.from != e.to)
            .cloned()
            .collect(),
        total,
    }
}

/// Orders layer l by the mean position of each node's neighbors (ties by previous position, then id).
fn sweep<'a>(
    layers: &mut [Vec<&'a str>],
    pos: &mut HashMap<&'a str, usize>,
    l: usize,
    neighbors: impl Fn(&str) -> Vec<&'a str>,
) {
    let key: HashMap<&str, f64> = layers[l]
        .iter()
        .map(|&id| {
            let ns = neighbors(id);
            (
                id,
                if ns.is_empty() {
                    pos[id] as f64
                } else {
                    ns.iter().map(|n| pos[n] as f64).sum::<f64>() / ns.len() as f64
                },
            )
        })
        .collect();
    layers[l].sort_by(|a, b| {
        key[a]
            .partial_cmp(&key[b])
            .expect("finite")
            .then(pos[a].cmp(&pos[b]))
            .then_with(|| cmp_utf16(a, b))
    });
    for (i, id) in layers[l].iter().enumerate() {
        pos.insert(id, i);
    }
}

/// Deterministic layered layout, left to right along the edges: back edges found by a depth-first search in id order
/// are set aside, layers are longest paths from the sources, and four barycenter sweeps order each layer (ties by
/// previous position, then id).
pub fn layered_layout(view: &Graph) -> Layout {
    const ROW: f64 = 28.0;
    const GAP: f64 = 70.0;
    const MAX_LABEL: usize = 44;
    let mut ids: Vec<String> = view.nodes.iter().map(|n| n.id.clone()).collect();
    ids.sort_by(|a, b| cmp_utf16(a, b));
    let labels: HashMap<&str, String> = view
        .nodes
        .iter()
        .map(|n| {
            let len = js::utf16_len(&n.label);
            (
                n.id.as_str(),
                if len > MAX_LABEL {
                    format!("…{}", js::slice_utf16(&n.label, len - MAX_LABEL + 1, len))
                } else {
                    n.label.clone()
                },
            )
        })
        .collect();
    let mut succ: HashMap<&str, Vec<&str>> = ids.iter().map(|id| (id.as_str(), vec![])).collect();
    for e in &view.edges {
        if succ.contains_key(e.from.as_str()) && succ.contains_key(e.to.as_str()) && e.from != e.to
        {
            succ.get_mut(e.from.as_str()).expect("listed").push(&e.to);
        }
    }
    for list in succ.values_mut() {
        list.sort_by(|a, b| cmp_utf16(a, b));
    }

    let mut back: BTreeSet<(&str, &str)> = BTreeSet::new();
    let mut state: HashMap<&str, u8> = HashMap::new();
    for root in &ids {
        if state.contains_key(root.as_str()) {
            continue;
        }
        let mut stack: Vec<(&str, usize)> = vec![(root, 0)];
        state.insert(root, 1);
        while let Some(&(id, i)) = stack.last() {
            let children = &succ[id];
            if i < children.len() {
                stack.last_mut().expect("nonempty").1 += 1;
                let c = children[i];
                match state.get(c) {
                    Some(1) => {
                        back.insert((id, c));
                    }
                    None => {
                        state.insert(c, 1);
                        stack.push((c, 0));
                    }
                    _ => {}
                }
            } else {
                state.insert(id, 2);
                stack.pop();
            }
        }
    }
    let forward = |from: &str, to: &str| !back.contains(&(from, to));
    let mut preds: HashMap<&str, Vec<&str>> = ids.iter().map(|id| (id.as_str(), vec![])).collect();
    let mut indeg: HashMap<&str, usize> = ids.iter().map(|id| (id.as_str(), 0)).collect();
    for id in &ids {
        for &to in &succ[id.as_str()] {
            if !forward(id, to) {
                continue;
            }
            preds.get_mut(to).expect("listed").push(id);
            *indeg.get_mut(to).expect("listed") += 1;
        }
    }
    let mut layer: HashMap<&str, usize> = ids.iter().map(|id| (id.as_str(), 0)).collect();
    let mut queue: Vec<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|id| indeg[id] == 0)
        .collect();
    let mut q = 0;
    while q < queue.len() {
        let id = queue[q];
        q += 1;
        for &to in &succ[id] {
            if !forward(id, to) {
                continue;
            }
            let l = layer[to].max(layer[id] + 1);
            layer.insert(to, l);
            *indeg.get_mut(to).expect("listed") -= 1;
            if indeg[to] == 0 {
                queue.push(to);
            }
        }
    }
    let mut layers: Vec<Vec<&str>> = Vec::new();
    for id in &ids {
        let l = layer[id.as_str()];
        if layers.len() <= l {
            layers.resize(l + 1, vec![]);
        }
        layers[l].push(id);
    }
    let mut pos: HashMap<&str, usize> = HashMap::new();
    for list in &layers {
        for (i, id) in list.iter().enumerate() {
            pos.insert(id, i);
        }
    }
    for _ in 0..2 {
        for l in 1..layers.len() {
            sweep(&mut layers, &mut pos, l, |id| {
                preds[id]
                    .iter()
                    .copied()
                    .filter(|p| layer[p] == l - 1)
                    .collect()
            });
        }
        for l in (0..layers.len().saturating_sub(1)).rev() {
            sweep(&mut layers, &mut pos, l, |id| {
                succ[id]
                    .iter()
                    .copied()
                    .filter(|c| forward(id, c) && layer[c] == l + 1)
                    .collect()
            });
        }
    }
    let mut nodes: Vec<LayoutNode> = Vec::new();
    let mut by_id: HashMap<&str, usize> = HashMap::new();
    let mut x = 10.0;
    let mut height: f64 = 0.0;
    for list in &layers {
        let mut col_width: f64 = 0.0;
        for (i, &id) in list.iter().enumerate() {
            let label = labels[id].clone();
            let w = js::utf16_len(&label) as f64 * 7.0 + 16.0;
            col_width = col_width.max(w);
            by_id.insert(id, nodes.len());
            nodes.push(LayoutNode {
                id: id.to_string(),
                label,
                x,
                y: 10.0 + i as f64 * ROW,
                w,
            });
        }
        height = height.max(20.0 + list.len() as f64 * ROW);
        x += col_width + GAP;
    }
    // edges in the insertion order of the source's succ map (ids order), then target order
    let mut edges = Vec::new();
    for id in &ids {
        for &to in &succ[id.as_str()] {
            let a = &nodes[by_id[id.as_str()]];
            let b = &nodes[by_id[to]];
            let is_back = !forward(id, to);
            let x1 = if is_back { a.x } else { a.x + a.w };
            let x2 = if is_back { b.x + b.w } else { b.x };
            let y1 = a.y + 10.0;
            let y2 = b.y + 10.0;
            let bend = if is_back {
                -40.0
            } else {
                20.0_f64.max((x2 - x1) / 2.0)
            };
            edges.push(LayoutEdge {
                from: id.clone(),
                to: to.to_string(),
                back: is_back,
                d: format!(
                    "M{} {} C{} {} {} {} {} {}",
                    n2s(x1),
                    n2s(y1),
                    n2s(x1 + bend),
                    n2s(y1),
                    n2s(x2 - bend),
                    n2s(y2),
                    n2s(x2),
                    n2s(y2)
                ),
            });
        }
    }
    nodes.sort_by(|p, q| cmp_utf16(&p.id, &q.id));
    Layout {
        nodes,
        edges,
        width: (x - GAP + 10.0).max(200.0),
        height: height.max(40.0),
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The layout as an SVG element; every text is escaped; the focus node is marked.
pub fn graph_svg(layout: &Layout, focus: Option<&str>) -> String {
    let mut parts = vec![
        format!("<svg xmlns=\"http://www.w3.org/2000/svg\" class=\"graph\" width=\"{}\" height=\"{}\" viewBox=\"0 0 {} {}\">", n2s(layout.width), n2s(layout.height), n2s(layout.width), n2s(layout.height)),
        "<defs><marker id=\"arrow\" viewBox=\"0 0 10 10\" refX=\"10\" refY=\"5\" markerWidth=\"6\" markerHeight=\"6\" orient=\"auto\"><path d=\"M0 0L10 5L0 10z\"/></marker></defs>".to_string(),
    ];
    for e in &layout.edges {
        parts.push(format!("<path class=\"edge{}\" d=\"{}\" marker-end=\"url(#arrow)\"><title>{} -&gt; {}</title></path>", if e.back { " back" } else { "" }, e.d, esc(&e.from), esc(&e.to)));
    }
    for n in &layout.nodes {
        parts.push(format!(
            "<g class=\"node{}\" data-id=\"{}\"><title>{}</title><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"20\" rx=\"3\"/><text x=\"{}\" y=\"{}\">{}</text></g>",
            if Some(n.id.as_str()) == focus { " focus" } else { "" },
            esc(&n.id),
            esc(&n.id),
            n2s(n.x),
            n2s(n.y),
            n2s(n.w),
            n2s(n.x + 8.0),
            n2s(n.y + 14.0),
            esc(&n.label)
        ));
    }
    parts.push("</svg>".into());
    parts.concat()
}

#[allow(dead_code)]
type Unused = BTreeMap<(), ()>;
