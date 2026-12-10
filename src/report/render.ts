import { shortRev } from "../ops.ts";
import type { ReportData } from "./data.ts";
import { graphSvg, layeredLayout, viewGraph } from "./layout.ts";

/** Above this many modules the graph shows the best-connected ones and asks for a focus. */
export const MODULE_CAP = 300;
const FOCUS_DEPTH = 2;

function escapeHtml(s: string): string {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;");
}

/** JSON for a script element: "<" never appears raw, so no text can close the element. */
function scriptJson(value: unknown): string {
  return JSON.stringify(value).replace(/</g, "\\u003c").replace(/\u2028/g, "\\u2028").replace(/\u2029/g, "\\u2029");
}

const esc = escapeHtml;

function table(head: readonly string[], rows: readonly string[][], attrs: readonly string[] = []): string {
  if (rows.length === 0) return '<p class="empty">none</p>';
  return `<table><thead><tr>${head.map((h) => `<th>${esc(h)}</th>`).join("")}</tr></thead><tbody>${rows.map((r, i) => `<tr${attrs[i] ?? ""}>${r.map((c) => `<td>${c}`).join("")}</tr>`).join("")}</tbody></table>`;
}

function options(values: readonly string[]): string {
  return ['<option value="">all</option>', ...[...new Set(values)].sort().map((v) => `<option value="${esc(v)}">${esc(v)}</option>`)].join("");
}

function summary(d: ReportData): string {
  const rows = d.projects.map((p) => [esc(p.name || "(root)"), esc(p.owner || "-"), String(p.files), String(p.symbols), esc(p.languages.map((l) => `${l.language} ${l.files} (${l.depth})`).join(", "))]);
  const files = d.projects.reduce((n, p) => n + p.files, 0);
  const symbols = d.projects.reduce((n, p) => n + p.symbols, 0);
  return `<section id="summary"><h2>Workspace</h2><p>${d.projects.length} project(s), ${files} files, ${symbols} symbols, ${d.services.length} service(s), ${d.findings.length} finding(s), ${d.entryPoints.length} entry point(s)</p>${table(["project", "owner", "files", "symbols", "languages"], rows)}</section>`;
}

function services(d: ReportData): string {
  const nodes = d.services.map((s) => ({ id: s.name, label: s.name }));
  const pairs = new Map<string, { from: string; to: string }>();
  for (const l of d.links) if (l.fromService !== l.toService) pairs.set(`${l.fromService}\u0000${l.toService}`, { from: l.fromService, to: l.toService });
  const svg = nodes.length > 0 ? graphSvg(layeredLayout({ nodes, edges: [...pairs.values()] }), null) : "";
  const svcRows = d.services.map((s) => [esc(s.name), esc(s.owner || "-"), esc(s.system || "-"), esc(s.lifecycle || "-"), esc(s.dir || "."), esc(s.manifest || "-")]);
  const linkRows = d.links.map((l) => [esc(l.kind), esc(`${l.fromService} -> ${l.toService}`), `<code>${esc(l.from)}</code>`, `<code>${esc(l.to)}</code>`, esc(l.detail), `<code>${esc(l.at)}</code>`]);
  return `<section id="services"><h2>Services</h2><div class="scroll">${svg}</div>${table(["service", "owner", "system", "lifecycle", "directory", "manifest"], svcRows)}<h3>Links</h3>${table(["kind", "services", "from", "to", "detail", "at"], linkRows)}</section>`;
}

function modules(d: ReportData): string {
  const view = viewGraph(d.modules, null, FOCUS_DEPTH, MODULE_CAP);
  const note = view.total > view.nodes.length ? `showing the ${view.nodes.length} best-connected of ${view.total} modules; focus to see more` : `${view.nodes.length} modules, ${view.edges.length} imports`;
  return `<section id="modules"><h2>Module graph</h2>
<form id="focus-form"><label>focus <input id="focus" list="module-ids" size="50" placeholder="module path, e.g. src/db.ts"></label> <label>depth <input id="focus-depth" type="number" min="1" max="10" value="${FOCUS_DEPTH}"></label> <button type="submit">show</button> <button type="button" id="focus-clear">all</button></form>
<datalist id="module-ids">${d.modules.nodes.map((n) => `<option value="${esc(n.id)}">`).join("")}</datalist>
<p id="graph-note">${esc(note)}</p><div class="scroll" id="module-graph">${graphSvg(layeredLayout(view), null)}</div></section>`;
}

function findings(d: ReportData): string {
  const rows = d.findings.map((f) => [
    String(f.risk),
    esc(f.severity),
    `<code>${esc(f.ruleId)}</code>`,
    esc(f.message),
    `<code>${esc(f.at)}</code>`,
    esc(f.owners.join(" ") || "-"),
    esc(f.triage),
    `<code class="id">${esc(f.id)}</code>`,
  ]);
  const attrs = d.findings.map((f) => ` class="finding" data-family="${esc(f.family)}" data-severity="${esc(f.severity)}" data-owner="${esc(f.owners.join("\n"))}" data-triage="${esc(f.triage)}"`);
  const filter = (name: string, values: readonly string[]) => `<label>${name} <select data-filter="${name}">${options(values)}</select></label>`;
  return `<section id="findings"><h2>Findings</h2><form id="filters">${filter("family", d.findings.map((f) => f.family))} ${filter("severity", d.findings.map((f) => f.severity))} ${filter("owner", d.findings.flatMap((f) => f.owners))} ${filter("triage", d.findings.map((f) => f.triage))} <span id="finding-count">${d.findings.length} shown</span></form>${table(["risk", "severity", "rule", "message", "at", "owner", "triage", "id"], rows, attrs)}</section>`;
}

function entryPoints(d: ReportData): string {
  const rows = d.entryPoints.map((e) => [
    esc(e.kind),
    esc(e.detail) + (e.retryable ? " (retryable)" : ""),
    `<code>${esc(e.target)}</code>`,
    e.effects.length === 0 ? "-" : e.effects.map((x) => esc(`${x.kind} ${x.operation} ${x.target}${x.idempotent ? "" : " (not idempotent)"}`)).join("<br>"),
  ]);
  return `<section id="entry-points"><h2>Entry points</h2>${table(["kind", "trigger", "handler", "effects (transitive)"], rows)}</section>`;
}

function blast(d: ReportData): string {
  const b = d.blast;
  if (b === null) return "";
  const rows = [
    ...b.links.map((l) => [esc(l.classification), esc(l.change), esc(l.subject), esc(l.reason), esc(l.consumers.map((c) => `${c.service} ${c.at}`).join(", "))]),
    ...b.entryPoints.map((e) => [esc(e.classification), esc(`entry point ${e.change}`), esc(`${e.kind} ${e.detail}`), `<code>${esc(e.target)}</code>`, ""]),
    ...b.symbols.map((s) => [esc(s.classification), esc(s.change), `<code>${esc(s.target)}</code>`, esc(s.reasons.join("; ")), esc(s.externalDependents.join(", "))]),
  ];
  return `<section id="blast"><h2>Blast radius ${esc(shortRev(b.base))}..${esc(shortRev(b.head))}: ${esc(b.classification)}</h2><p>${b.changedFiles.length} changed source file(s): ${esc(b.changedFiles.join(", ") || "none")}</p>${table(["class", "change", "subject", "reason", "affects"], rows)}</section>`;
}

const CSS = `body{font:14px/1.45 system-ui,-apple-system,"Segoe UI",sans-serif;margin:0 auto;max-width:1400px;padding:0 16px 40px;color:#1d1d1f}
h1{font-size:22px}h2{font-size:18px;border-bottom:1px solid #ddd;padding-bottom:4px;margin-top:32px}h3{font-size:15px}
nav a{margin-right:12px}table{border-collapse:collapse;width:100%;margin:8px 0}th,td{border:1px solid #e3e3e3;padding:3px 6px;text-align:left;vertical-align:top}
th{background:#f5f5f7}code{font:12px ui-monospace,Menlo,Consolas,monospace}code.id{color:#777}.empty{color:#777}
.scroll{overflow:auto;max-height:640px;border:1px solid #eee}svg.graph{font:12px ui-monospace,Menlo,Consolas,monospace}
.node rect{fill:#eef4ff;stroke:#4a72b0}.node.focus rect{fill:#ffe9b3;stroke:#b07a00;stroke-width:2}.node{cursor:pointer}
.edge{fill:none;stroke:#8a9bb5}.edge.back{stroke:#d26a5c;stroke-dasharray:4 3}marker path{fill:#8a9bb5}form{margin:8px 0}tr.hidden{display:none}`;

/** Filters the findings table; refocuses the module graph with the embedded layout functions. */
const SCRIPT = `const data = JSON.parse(document.getElementById("skim-data").textContent);
const viewGraph = ${viewGraph.toString()};
const layeredLayout = ${layeredLayout.toString()};
const graphSvg = ${graphSvg.toString()};
const CAP = ${MODULE_CAP};
function applyFilters() {
  const active = [...document.querySelectorAll("[data-filter]")].map((s) => [s.dataset.filter, s.value]).filter(([, v]) => v !== "");
  let shown = 0;
  for (const row of document.querySelectorAll("tr.finding")) {
    const ok = active.every(([k, v]) => (k === "owner" ? row.dataset.owner.split("\\n").includes(v) : row.dataset[k] === v));
    row.classList.toggle("hidden", !ok);
    if (ok) shown++;
  }
  document.getElementById("finding-count").textContent = shown + " shown";
}
for (const s of document.querySelectorAll("[data-filter]")) s.addEventListener("change", applyFilters);
function drawModules(focus) {
  const depth = Math.max(1, Number(document.getElementById("focus-depth").value) || 1);
  const known = focus !== null && data.modules.nodes.some((n) => n.id === focus);
  const view = viewGraph(data.modules, known ? focus : null, depth, CAP);
  document.getElementById("module-graph").innerHTML = graphSvg(layeredLayout(view), known ? focus : null);
  const note = focus !== null && !known ? "no module " + focus + "; showing all. " : "";
  document.getElementById("graph-note").textContent = note + (view.total > view.nodes.length ? "showing the " + view.nodes.length + " best-connected of " + view.total + " modules; focus to see more" : view.nodes.length + " modules, " + view.edges.length + " imports");
}
document.getElementById("focus-form").addEventListener("submit", (e) => { e.preventDefault(); drawModules(document.getElementById("focus").value.trim() || null); });
document.getElementById("focus-clear").addEventListener("click", () => { document.getElementById("focus").value = ""; drawModules(null); });
document.getElementById("module-graph").addEventListener("click", (e) => {
  const g = e.target.closest(".node");
  if (!g) return;
  document.getElementById("focus").value = g.dataset.id;
  drawModules(g.dataset.id);
});`;

/** One self-contained HTML page: inline CSS and script, no external resources, no timestamps. */
export function renderReport(d: ReportData): string {
  const generated = d.commit === null ? "generated from the working tree (no git commit)" : `generated at commit ${d.commit}`;
  return `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'">
<title>skim report</title><style>${CSS}</style></head><body>
<h1>skim report</h1><p>${esc(generated)}</p>
<nav><a href="#summary">workspace</a><a href="#services">services</a><a href="#modules">modules</a><a href="#findings">findings</a><a href="#entry-points">entry points</a>${d.blast ? '<a href="#blast">blast</a>' : ""}</nav>
${summary(d)}
${services(d)}
${modules(d)}
${findings(d)}
${entryPoints(d)}
${blast(d)}
<script type="application/json" id="skim-data">${scriptJson(d)}</script>
<script>${SCRIPT}</script>
</body></html>
`;
}
