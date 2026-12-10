/**
 * Module and service graph layout and SVG. These functions are self-contained (no imports, no outer
 * references): the report renders the initial SVG with them in TS and embeds their source in the page,
 * so the focus filter lays out a neighborhood with the same code.
 */

export interface LayoutNode {
  id: string;
  label: string;
  x: number;
  y: number;
  w: number;
}

export interface LayoutEdge {
  from: string;
  to: string;
  /** SVG path data. */
  d: string;
  /** Closes a cycle (drawn against the layer order). */
  back: boolean;
}

export interface Layout {
  nodes: LayoutNode[];
  edges: LayoutEdge[];
  width: number;
  height: number;
}

export interface GraphView {
  nodes: { id: string; label: string }[];
  edges: { from: string; to: string }[];
  /** Nodes before the cap. */
  total: number;
}

/**
 * The nodes to draw: within depth hops of focus (both directions) when focus is set, else all; above max
 * nodes, the max highest-degree ones (ties by id), always keeping the focus.
 */
export function viewGraph(
  all: { nodes: { id: string; label: string }[]; edges: { from: string; to: string }[] },
  focus: string | null,
  depth: number,
  max: number,
): GraphView {
  let keep = new Set(all.nodes.map((n) => n.id));
  if (focus !== null) {
    const adj = new Map<string, string[]>();
    for (const e of all.edges) {
      if (!adj.has(e.from)) adj.set(e.from, []);
      if (!adj.has(e.to)) adj.set(e.to, []);
      adj.get(e.from)!.push(e.to);
      adj.get(e.to)!.push(e.from);
    }
    keep = new Set([focus]);
    let frontier = [focus];
    for (let d = 0; d < depth && frontier.length > 0; d++) {
      const next: string[] = [];
      for (const n of frontier) for (const m of adj.get(n) ?? []) if (!keep.has(m)) (keep.add(m), next.push(m));
      frontier = next;
    }
  }
  const total = keep.size;
  if (keep.size > max) {
    const degree = new Map<string, number>();
    for (const e of all.edges) {
      if (keep.has(e.from) && keep.has(e.to)) {
        degree.set(e.from, (degree.get(e.from) ?? 0) + 1);
        degree.set(e.to, (degree.get(e.to) ?? 0) + 1);
      }
    }
    const ranked = [...keep].sort((a, b) => (a === focus ? -1 : b === focus ? 1 : 0) || (degree.get(b) ?? 0) - (degree.get(a) ?? 0) || (a < b ? -1 : a > b ? 1 : 0));
    keep = new Set(ranked.slice(0, max));
  }
  return {
    nodes: all.nodes.filter((n) => keep.has(n.id)),
    edges: all.edges.filter((e) => keep.has(e.from) && keep.has(e.to) && e.from !== e.to),
    total,
  };
}

/**
 * Deterministic layered layout, left to right along the edges: back edges found by a depth-first search
 * in id order are set aside, layers are longest paths from the sources, and four barycenter sweeps order
 * each layer (ties by previous position, then id).
 */
export function layeredLayout(view: { nodes: { id: string; label: string }[]; edges: { from: string; to: string }[] }): Layout {
  const ROW = 28;
  const GAP = 70;
  const MAX_LABEL = 44;
  const cmp = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);
  const ids = view.nodes.map((n) => n.id).sort(cmp);
  const labels = new Map(view.nodes.map((n) => [n.id, n.label.length > MAX_LABEL ? `…${n.label.slice(n.label.length - MAX_LABEL + 1)}` : n.label]));
  const succ = new Map<string, string[]>(ids.map((id) => [id, []]));
  for (const e of view.edges) if (succ.has(e.from) && succ.has(e.to) && e.from !== e.to) succ.get(e.from)!.push(e.to);
  for (const list of succ.values()) list.sort(cmp);

  const back = new Set<string>();
  const state = new Map<string, number>();
  for (const root of ids) {
    if (state.has(root)) continue;
    const stack: { id: string; i: number }[] = [{ id: root, i: 0 }];
    state.set(root, 1);
    while (stack.length > 0) {
      const top = stack[stack.length - 1]!;
      const children = succ.get(top.id)!;
      if (top.i < children.length) {
        const c = children[top.i++]!;
        const s = state.get(c);
        if (s === 1) back.add(`${top.id}\u0000${c}`);
        else if (s === undefined) {
          state.set(c, 1);
          stack.push({ id: c, i: 0 });
        }
      } else {
        state.set(top.id, 2);
        stack.pop();
      }
    }
  }
  const forward = (from: string, to: string) => !back.has(`${from}\u0000${to}`);
  const preds = new Map<string, string[]>(ids.map((id) => [id, []]));
  const indeg = new Map<string, number>(ids.map((id) => [id, 0]));
  for (const [from, list] of succ) {
    for (const to of list) {
      if (!forward(from, to)) continue;
      preds.get(to)!.push(from);
      indeg.set(to, indeg.get(to)! + 1);
    }
  }
  const layer = new Map<string, number>(ids.map((id) => [id, 0]));
  const queue = ids.filter((id) => indeg.get(id) === 0);
  for (let q = 0; q < queue.length; q++) {
    const id = queue[q]!;
    for (const to of succ.get(id)!) {
      if (!forward(id, to)) continue;
      layer.set(to, Math.max(layer.get(to)!, layer.get(id)! + 1));
      indeg.set(to, indeg.get(to)! - 1);
      if (indeg.get(to) === 0) queue.push(to);
    }
  }
  const layers: string[][] = [];
  for (const id of ids) (layers[layer.get(id)!] ??= []).push(id);
  for (let l = 0; l < layers.length; l++) layers[l] ??= [];
  const pos = new Map<string, number>();
  const place = () => layers.forEach((list) => list.forEach((id, i) => pos.set(id, i)));
  place();
  const sweep = (l: number, neighbors: (id: string) => string[]) => {
    const key = new Map<string, number>();
    for (const id of layers[l]!) {
      const ns = neighbors(id);
      key.set(id, ns.length === 0 ? pos.get(id)! : ns.reduce((s, n) => s + pos.get(n)!, 0) / ns.length);
    }
    layers[l]!.sort((a, b) => key.get(a)! - key.get(b)! || pos.get(a)! - pos.get(b)! || cmp(a, b));
    layers[l]!.forEach((id, i) => pos.set(id, i));
  };
  const children = (id: string) => succ.get(id)!.filter((to) => forward(id, to));
  for (let round = 0; round < 2; round++) {
    for (let l = 1; l < layers.length; l++) sweep(l, (id) => preds.get(id)!.filter((p) => layer.get(p) === l - 1));
    for (let l = layers.length - 2; l >= 0; l--) sweep(l, (id) => children(id).filter((c) => layer.get(c) === l + 1));
  }
  const nodes: LayoutNode[] = [];
  const byId = new Map<string, LayoutNode>();
  let x = 10;
  let height = 0;
  for (const list of layers) {
    let colWidth = 0;
    list.forEach((id, i) => {
      const label = labels.get(id)!;
      const n = { id, label, x, y: 10 + i * ROW, w: label.length * 7 + 16 };
      colWidth = Math.max(colWidth, n.w);
      nodes.push(n);
      byId.set(id, n);
    });
    height = Math.max(height, 20 + list.length * ROW);
    x += colWidth + GAP;
  }
  const edges: LayoutEdge[] = [];
  for (const [from, list] of succ) {
    for (const to of list) {
      const a = byId.get(from)!;
      const b = byId.get(to)!;
      const isBack = !forward(from, to);
      const x1 = isBack ? a.x : a.x + a.w;
      const x2 = isBack ? b.x + b.w : b.x;
      const y1 = a.y + 10;
      const y2 = b.y + 10;
      const bend = isBack ? -40 : Math.max(20, (x2 - x1) / 2);
      edges.push({ from, to, back: isBack, d: `M${x1} ${y1} C${x1 + bend} ${y1} ${x2 - bend} ${y2} ${x2} ${y2}` });
    }
  }
  nodes.sort((p, q) => cmp(p.id, q.id));
  return { nodes, edges, width: Math.max(x - GAP + 10, 200), height: Math.max(height, 40) };
}

/** The layout as an SVG element; every text is escaped; the focus node is marked. */
export function graphSvg(layout: Layout, focus: string | null): string {
  const esc = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;");
  const parts = [
    `<svg xmlns="http://www.w3.org/2000/svg" class="graph" width="${layout.width}" height="${layout.height}" viewBox="0 0 ${layout.width} ${layout.height}">`,
    '<defs><marker id="arrow" viewBox="0 0 10 10" refX="10" refY="5" markerWidth="6" markerHeight="6" orient="auto"><path d="M0 0L10 5L0 10z"/></marker></defs>',
  ];
  for (const e of layout.edges) parts.push(`<path class="edge${e.back ? " back" : ""}" d="${e.d}" marker-end="url(#arrow)"><title>${esc(e.from)} -&gt; ${esc(e.to)}</title></path>`);
  for (const n of layout.nodes) {
    parts.push(
      `<g class="node${n.id === focus ? " focus" : ""}" data-id="${esc(n.id)}"><title>${esc(n.id)}</title><rect x="${n.x}" y="${n.y}" width="${n.w}" height="20" rx="3"/><text x="${n.x + 8}" y="${n.y + 14}">${esc(n.label)}</text></g>`,
    );
  }
  parts.push("</svg>");
  return parts.join("");
}
