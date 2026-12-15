//! Source of the layout functions embedded in the report page (generated from src/report/layout.ts by Bun).

pub const VIEW_GRAPH_JS: &str = r#"function viewGraph(all, focus, depth, max) {
  let keep = new Set(all.nodes.map((n) => n.id));
  if (focus !== null) {
    const adj = new Map;
    for (const e of all.edges) {
      if (!adj.has(e.from))
        adj.set(e.from, []);
      if (!adj.has(e.to))
        adj.set(e.to, []);
      adj.get(e.from).push(e.to);
      adj.get(e.to).push(e.from);
    }
    keep = new Set([focus]);
    let frontier = [focus];
    for (let d = 0;d < depth && frontier.length > 0; d++) {
      const next = [];
      for (const n of frontier)
        for (const m of adj.get(n) ?? [])
          if (!keep.has(m))
            keep.add(m), next.push(m);
      frontier = next;
    }
  }
  const total = keep.size;
  if (keep.size > max) {
    const degree = new Map;
    for (const e of all.edges)
      if (keep.has(e.from) && keep.has(e.to)) {
        degree.set(e.from, (degree.get(e.from) ?? 0) + 1);
        degree.set(e.to, (degree.get(e.to) ?? 0) + 1);
      }
    const ranked = [...keep].sort((a, b) => (a === focus ? -1 : b === focus ? 1 : 0) || (degree.get(b) ?? 0) - (degree.get(a) ?? 0) || (a < b ? -1 : a > b ? 1 : 0));
    keep = new Set(ranked.slice(0, max));
  }
  return {
    nodes: all.nodes.filter((n) => keep.has(n.id)),
    edges: all.edges.filter((e) => keep.has(e.from) && keep.has(e.to) && e.from !== e.to),
    total
  };
}"#;
pub const LAYERED_LAYOUT_JS: &str = r#"function layeredLayout(view) {
  const cmp = (a, b) => a < b ? -1 : a > b ? 1 : 0, ids = view.nodes.map((n) => n.id).sort(cmp), labels = new Map(view.nodes.map((n) => [n.id, n.label.length > 44 ? `\u2026${n.label.slice(n.label.length - 44 + 1)}` : n.label])), succ = new Map(ids.map((id) => [id, []]));
  for (const e of view.edges)
    if (succ.has(e.from) && succ.has(e.to) && e.from !== e.to)
      succ.get(e.from).push(e.to);
  for (const list of succ.values())
    list.sort(cmp);
  const back = new Set, state = new Map;
  for (const root of ids) {
    if (state.has(root))
      continue;
    const stack = [{ id: root, i: 0 }];
    state.set(root, 1);
    while (stack.length > 0) {
      const top = stack[stack.length - 1], children = succ.get(top.id);
      if (top.i < children.length) {
        const c = children[top.i++], s = state.get(c);
        if (s === 1)
          back.add(`${top.id}\x00${c}`);
        else if (s === void 0) {
          state.set(c, 1);
          stack.push({ id: c, i: 0 });
        }
      } else {
        state.set(top.id, 2);
        stack.pop();
      }
    }
  }
  const forward = (from, to) => !back.has(`${from}\x00${to}`), preds = new Map(ids.map((id) => [id, []])), indeg = new Map(ids.map((id) => [id, 0]));
  for (const [from, list] of succ)
    for (const to of list) {
      if (!forward(from, to))
        continue;
      preds.get(to).push(from);
      indeg.set(to, indeg.get(to) + 1);
    }
  const layer = new Map(ids.map((id) => [id, 0])), queue = ids.filter((id) => indeg.get(id) === 0);
  for (let q = 0;q < queue.length; q++) {
    const id = queue[q];
    for (const to of succ.get(id)) {
      if (!forward(id, to))
        continue;
      layer.set(to, Math.max(layer.get(to), layer.get(id) + 1));
      indeg.set(to, indeg.get(to) - 1);
      if (indeg.get(to) === 0)
        queue.push(to);
    }
  }
  const layers = [];
  for (const id of ids)
    (layers[layer.get(id)] ??= []).push(id);
  for (let l = 0;l < layers.length; l++)
    layers[l] ??= [];
  const pos = new Map;
  (() => layers.forEach((list) => list.forEach((id, i) => pos.set(id, i))))();
  const sweep = (l, neighbors) => {
    const key = new Map;
    for (const id of layers[l]) {
      const ns = neighbors(id);
      key.set(id, ns.length === 0 ? pos.get(id) : ns.reduce((s, n) => s + pos.get(n), 0) / ns.length);
    }
    layers[l].sort((a, b) => key.get(a) - key.get(b) || pos.get(a) - pos.get(b) || cmp(a, b));
    layers[l].forEach((id, i) => pos.set(id, i));
  }, children = (id) => succ.get(id).filter((to) => forward(id, to));
  for (let round = 0;round < 2; round++) {
    for (let l = 1;l < layers.length; l++)
      sweep(l, (id) => preds.get(id).filter((p) => layer.get(p) === l - 1));
    for (let l = layers.length - 2;l >= 0; l--)
      sweep(l, (id) => children(id).filter((c) => layer.get(c) === l + 1));
  }
  const nodes = [], byId = new Map;
  let x = 10, height = 0;
  for (const list of layers) {
    let colWidth = 0;
    list.forEach((id, i) => {
      const label = labels.get(id), n = { id, label, x, y: 10 + i * 28, w: label.length * 7 + 16 };
      colWidth = Math.max(colWidth, n.w);
      nodes.push(n);
      byId.set(id, n);
    });
    height = Math.max(height, 20 + list.length * 28);
    x += colWidth + 70;
  }
  const edges = [];
  for (const [from, list] of succ)
    for (const to of list) {
      const a = byId.get(from), b = byId.get(to), isBack = !forward(from, to), x1 = isBack ? a.x : a.x + a.w, x2 = isBack ? b.x + b.w : b.x, y1 = a.y + 10, y2 = b.y + 10, bend = isBack ? -40 : Math.max(20, (x2 - x1) / 2);
      edges.push({ from, to, back: isBack, d: `M${x1} ${y1} C${x1 + bend} ${y1} ${x2 - bend} ${y2} ${x2} ${y2}` });
    }
  nodes.sort((p, q) => cmp(p.id, q.id));
  return { nodes, edges, width: Math.max(x - 70 + 10, 200), height: Math.max(height, 40) };
}"#;
pub const GRAPH_SVG_JS: &str = r#"function graphSvg(layout, focus) {
  const esc = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;"), parts = [
    `<svg xmlns="http://www.w3.org/2000/svg" class="graph" width="${layout.width}" height="${layout.height}" viewBox="0 0 ${layout.width} ${layout.height}">`,
    '<defs><marker id="arrow" viewBox="0 0 10 10" refX="10" refY="5" markerWidth="6" markerHeight="6" orient="auto"><path d="M0 0L10 5L0 10z"/></marker></defs>'
  ];
  for (const e of layout.edges)
    parts.push(`<path class="edge${e.back ? " back" : ""}" d="${e.d}" marker-end="url(#arrow)"><title>${esc(e.from)} -&gt; ${esc(e.to)}</title></path>`);
  for (const n of layout.nodes)
    parts.push(`<g class="node${n.id === focus ? " focus" : ""}" data-id="${esc(n.id)}"><title>${esc(n.id)}</title><rect x="${n.x}" y="${n.y}" width="${n.w}" height="20" rx="3"/><text x="${n.x + 8}" y="${n.y + 14}">${esc(n.label)}</text></g>`);
  parts.push("</svg>");
  return parts.join("");
}"#;
