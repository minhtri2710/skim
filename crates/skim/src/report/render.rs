//! One self-contained HTML page: inline CSS and script, no external resources, no timestamps (src/report/render.ts).

use super::data::ReportData;
use super::layout::{Graph, graph_svg, layered_layout, view_graph};
use super::layout_js::{GRAPH_SVG_JS, LAYERED_LAYOUT_JS, VIEW_GRAPH_JS};
use crate::ops::short_rev;
use skim_core::js;

/// Above this many modules the graph shows the best-connected ones and asks for a focus.
pub const MODULE_CAP: usize = 300;
const FOCUS_DEPTH: usize = 2;

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// JSON for a script element: "<" never appears raw, so no text can close the element.
fn script_json(d: &ReportData) -> String {
    d.to_js()
        .to_json()
        .replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn table(head: &[&str], rows: &[Vec<String>], attrs: &[String]) -> String {
    if rows.is_empty() {
        return "<p class=\"empty\">none</p>".into();
    }
    let th: String = head
        .iter()
        .map(|h| format!("<th>{}</th>", esc(h)))
        .collect();
    let tr: String = rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            format!(
                "<tr{}>{}</tr>",
                attrs.get(i).map_or("", String::as_str),
                r.iter().map(|c| format!("<td>{c}")).collect::<String>()
            )
        })
        .collect();
    format!("<table><thead><tr>{th}</tr></thead><tbody>{tr}</tbody></table>")
}

fn options(values: &[String]) -> String {
    let mut v: Vec<String> = values.to_vec();
    js::sort_strings(&mut v);
    v.dedup();
    std::iter::once("<option value=\"\">all</option>".to_string())
        .chain(
            v.iter()
                .map(|x| format!("<option value=\"{}\">{}</option>", esc(x), esc(x))),
        )
        .collect::<Vec<_>>()
        .join("")
}

fn summary(d: &ReportData) -> String {
    let rows: Vec<Vec<String>> = d
        .projects
        .iter()
        .map(|p| {
            vec![
                esc(if p.name.is_empty() { "(root)" } else { &p.name }),
                esc(if p.owner.is_empty() { "-" } else { &p.owner }),
                p.files.to_string(),
                p.symbols.to_string(),
                esc(&p
                    .languages
                    .iter()
                    .map(|l| format!("{} {} ({})", l.language, l.files, l.depth))
                    .collect::<Vec<_>>()
                    .join(", ")),
            ]
        })
        .collect();
    let files: usize = d.projects.iter().map(|p| p.files).sum();
    let symbols: usize = d.projects.iter().map(|p| p.symbols).sum();
    format!(
        "<section id=\"summary\"><h2>Workspace</h2><p>{} project(s), {files} files, {symbols} symbols, {} service(s), {} finding(s), {} entry point(s)</p>{}</section>",
        d.projects.len(),
        d.services.len(),
        d.findings.len(),
        d.entry_points.len(),
        table(
            &["project", "owner", "files", "symbols", "languages"],
            &rows,
            &[]
        )
    )
}

fn services(d: &ReportData) -> String {
    let nodes: Vec<_> = d
        .services
        .iter()
        .map(|s| super::layout::GNode {
            id: s.name.clone(),
            label: s.name.clone(),
        })
        .collect();
    let mut pairs: std::collections::BTreeMap<(String, String), ()> =
        std::collections::BTreeMap::new();
    let mut order: Vec<(String, String)> = Vec::new();
    for l in &d.links {
        if l.from_service != l.to_service {
            let k = (l.from_service.clone(), l.to_service.clone());
            if pairs.insert(k.clone(), ()).is_none() {
                order.push(k);
            }
        }
    }
    let svg = if nodes.is_empty() {
        String::new()
    } else {
        graph_svg(
            &layered_layout(&Graph {
                nodes,
                edges: order
                    .into_iter()
                    .map(|(from, to)| super::layout::GEdge { from, to })
                    .collect(),
            }),
            None,
        )
    };
    let dash = |x: &str| esc(if x.is_empty() { "-" } else { x });
    let svc_rows: Vec<Vec<String>> = d
        .services
        .iter()
        .map(|s| {
            vec![
                esc(&s.name),
                dash(&s.owner),
                dash(&s.system),
                dash(&s.lifecycle),
                esc(if s.dir.is_empty() { "." } else { &s.dir }),
                dash(&s.manifest),
            ]
        })
        .collect();
    let link_rows: Vec<Vec<String>> = d
        .links
        .iter()
        .map(|l| {
            vec![
                esc(l.kind),
                esc(&format!("{} -> {}", l.from_service, l.to_service)),
                format!("<code>{}</code>", esc(&l.from)),
                format!("<code>{}</code>", esc(&l.to)),
                esc(&l.detail),
                format!("<code>{}</code>", esc(&l.at)),
            ]
        })
        .collect();
    format!(
        "<section id=\"services\"><h2>Services</h2><div class=\"scroll\">{svg}</div>{}<h3>Links</h3>{}</section>",
        table(
            &[
                "service",
                "owner",
                "system",
                "lifecycle",
                "directory",
                "manifest"
            ],
            &svc_rows,
            &[]
        ),
        table(
            &["kind", "services", "from", "to", "detail", "at"],
            &link_rows,
            &[]
        )
    )
}

fn modules(d: &ReportData) -> String {
    let view = view_graph(&d.modules, None, FOCUS_DEPTH, MODULE_CAP);
    let note = if view.total > view.nodes.len() {
        format!(
            "showing the {} best-connected of {} modules; focus to see more",
            view.nodes.len(),
            view.total
        )
    } else {
        format!("{} modules, {} imports", view.nodes.len(), view.edges.len())
    };
    let ids: String = d
        .modules
        .nodes
        .iter()
        .map(|n| format!("<option value=\"{}\">", esc(&n.id)))
        .collect();
    let svg = graph_svg(
        &layered_layout(&Graph {
            nodes: view.nodes,
            edges: view.edges,
        }),
        None,
    );
    format!(
        "<section id=\"modules\"><h2>Module graph</h2>\n<form id=\"focus-form\"><label>focus <input id=\"focus\" list=\"module-ids\" size=\"50\" placeholder=\"module path, e.g. src/db.ts\"></label> <label>depth <input id=\"focus-depth\" type=\"number\" min=\"1\" max=\"10\" value=\"{FOCUS_DEPTH}\"></label> <button type=\"submit\">show</button> <button type=\"button\" id=\"focus-clear\">all</button></form>\n<datalist id=\"module-ids\">{ids}</datalist>\n<p id=\"graph-note\">{}</p><div class=\"scroll\" id=\"module-graph\">{svg}</div></section>",
        esc(&note)
    )
}

fn findings(d: &ReportData) -> String {
    let rows: Vec<Vec<String>> = d
        .findings
        .iter()
        .map(|f| {
            vec![
                f.risk.to_string(),
                esc(&f.severity),
                format!("<code>{}</code>", esc(&f.rule_id)),
                esc(&f.message),
                format!("<code>{}</code>", esc(&f.at)),
                esc(&if f.owners.is_empty() {
                    "-".to_string()
                } else {
                    f.owners.join(" ")
                }),
                esc(&f.triage),
                format!("<code class=\"id\">{}</code>", esc(&f.id)),
            ]
        })
        .collect();
    let attrs: Vec<String> = d.findings.iter().map(|f| format!(" class=\"finding\" data-family=\"{}\" data-severity=\"{}\" data-owner=\"{}\" data-triage=\"{}\"", esc(&f.family), esc(&f.severity), esc(&f.owners.join("\n")), esc(&f.triage))).collect();
    let filter = |name: &str, values: Vec<String>| {
        format!(
            "<label>{name} <select data-filter=\"{name}\">{}</select></label>",
            options(&values)
        )
    };
    format!(
        "<section id=\"findings\"><h2>Findings</h2><form id=\"filters\">{} {} {} {} <span id=\"finding-count\">{} shown</span></form>{}</section>",
        filter(
            "family",
            d.findings.iter().map(|f| f.family.clone()).collect()
        ),
        filter(
            "severity",
            d.findings.iter().map(|f| f.severity.clone()).collect()
        ),
        filter(
            "owner",
            d.findings.iter().flat_map(|f| f.owners.clone()).collect()
        ),
        filter(
            "triage",
            d.findings.iter().map(|f| f.triage.clone()).collect()
        ),
        d.findings.len(),
        table(
            &[
                "risk", "severity", "rule", "message", "at", "owner", "triage", "id"
            ],
            &rows,
            &attrs
        )
    )
}

fn entry_points(d: &ReportData) -> String {
    let rows: Vec<Vec<String>> = d
        .entry_points
        .iter()
        .map(|e| {
            vec![
                esc(&e.kind),
                format!(
                    "{}{}",
                    esc(&e.detail),
                    if e.retryable { " (retryable)" } else { "" }
                ),
                format!("<code>{}</code>", esc(&e.target)),
                if e.effects.is_empty() {
                    "-".to_string()
                } else {
                    e.effects
                        .iter()
                        .map(|x| {
                            esc(&format!(
                                "{} {} {}{}",
                                x.kind,
                                x.operation,
                                x.target,
                                if x.idempotent {
                                    ""
                                } else {
                                    " (not idempotent)"
                                }
                            ))
                        })
                        .collect::<Vec<_>>()
                        .join("<br>")
                },
            ]
        })
        .collect();
    format!(
        "<section id=\"entry-points\"><h2>Entry points</h2>{}</section>",
        table(
            &["kind", "trigger", "handler", "effects (transitive)"],
            &rows,
            &[]
        )
    )
}

fn blast(d: &ReportData) -> String {
    let Some(b) = &d.blast else {
        return String::new();
    };
    let mut rows: Vec<Vec<String>> = Vec::new();
    for l in &b.links {
        rows.push(vec![
            esc(l.classification.name()),
            esc(l.change),
            esc(&l.subject),
            esc(&l.reason),
            esc(&l
                .consumers
                .iter()
                .map(|c| format!("{} {}", c.service, c.at))
                .collect::<Vec<_>>()
                .join(", ")),
        ]);
    }
    for e in &b.entry_points {
        rows.push(vec![
            esc(e.classification.name()),
            esc(&format!("entry point {}", e.change)),
            esc(&format!("{} {}", e.kind, e.detail)),
            format!("<code>{}</code>", esc(&e.target)),
            String::new(),
        ]);
    }
    for s in &b.symbols {
        rows.push(vec![
            esc(s.classification.name()),
            esc(s.change),
            format!("<code>{}</code>", esc(&s.target)),
            esc(&s.reasons.join("; ")),
            esc(&s.external_dependents.join(", ")),
        ]);
    }
    format!(
        "<section id=\"blast\"><h2>Blast radius {}..{}: {}</h2><p>{} changed source file(s): {}</p><h3>Lost</h3><pre>{}</pre>{}</section>",
        esc(&short_rev(&b.base)),
        esc(&short_rev(&b.head)),
        esc(b.classification.name()),
        b.changed_files.len(),
        esc(&if b.changed_files.is_empty() {
            "none".to_string()
        } else {
            b.changed_files.join(", ")
        }),
        esc(&b.lost.lines().join("\n")),
        table(
            &["class", "change", "subject", "reason", "affects"],
            &rows,
            &[]
        )
    )
}

const CSS: &str = r#"body{font:14px/1.45 system-ui,-apple-system,"Segoe UI",sans-serif;margin:0 auto;max-width:1400px;padding:0 16px 40px;color:#1d1d1f}
h1{font-size:22px}h2{font-size:18px;border-bottom:1px solid #ddd;padding-bottom:4px;margin-top:32px}h3{font-size:15px}
nav a{margin-right:12px}table{border-collapse:collapse;width:100%;margin:8px 0}th,td{border:1px solid #e3e3e3;padding:3px 6px;text-align:left;vertical-align:top}
th{background:#f5f5f7}code{font:12px ui-monospace,Menlo,Consolas,monospace}code.id{color:#777}.empty{color:#777}
.scroll{overflow:auto;max-height:640px;border:1px solid #eee}svg.graph{font:12px ui-monospace,Menlo,Consolas,monospace}
.node rect{fill:#eef4ff;stroke:#4a72b0}.node.focus rect{fill:#ffe9b3;stroke:#b07a00;stroke-width:2}.node{cursor:pointer}
.edge{fill:none;stroke:#8a9bb5}.edge.back{stroke:#d26a5c;stroke-dasharray:4 3}marker path{fill:#8a9bb5}form{margin:8px 0}tr.hidden{display:none}"#;

/// Filters the findings table; refocuses the module graph with the embedded layout functions.
fn script() -> String {
    format!(
        r#"const data = JSON.parse(document.getElementById("skim-data").textContent);
const viewGraph = {VIEW_GRAPH_JS};
const layeredLayout = {LAYERED_LAYOUT_JS};
const graphSvg = {GRAPH_SVG_JS};
const CAP = {MODULE_CAP};
function applyFilters() {{
  const active = [...document.querySelectorAll("[data-filter]")].map((s) => [s.dataset.filter, s.value]).filter(([, v]) => v !== "");
  let shown = 0;
  for (const row of document.querySelectorAll("tr.finding")) {{
    const ok = active.every(([k, v]) => (k === "owner" ? row.dataset.owner.split("\n").includes(v) : row.dataset[k] === v));
    row.classList.toggle("hidden", !ok);
    if (ok) shown++;
  }}
  document.getElementById("finding-count").textContent = shown + " shown";
}}
for (const s of document.querySelectorAll("[data-filter]")) s.addEventListener("change", applyFilters);
function drawModules(focus) {{
  const depth = Math.max(1, Number(document.getElementById("focus-depth").value) || 1);
  const known = focus !== null && data.modules.nodes.some((n) => n.id === focus);
  const view = viewGraph(data.modules, known ? focus : null, depth, CAP);
  document.getElementById("module-graph").innerHTML = graphSvg(layeredLayout(view), known ? focus : null);
  const note = focus !== null && !known ? "no module " + focus + "; showing all. " : "";
  document.getElementById("graph-note").textContent = note + (view.total > view.nodes.length ? "showing the " + view.nodes.length + " best-connected of " + view.total + " modules; focus to see more" : view.nodes.length + " modules, " + view.edges.length + " imports");
}}
document.getElementById("focus-form").addEventListener("submit", (e) => {{ e.preventDefault(); drawModules(document.getElementById("focus").value.trim() || null); }});
document.getElementById("focus-clear").addEventListener("click", () => {{ document.getElementById("focus").value = ""; drawModules(null); }});
document.getElementById("module-graph").addEventListener("click", (e) => {{
  const g = e.target.closest(".node");
  if (!g) return;
  document.getElementById("focus").value = g.dataset.id;
  drawModules(g.dataset.id);
}});"#
    )
}

pub fn render_report(d: &ReportData) -> String {
    let generated = match &d.commit {
        None => "generated from the working tree (no git commit)".to_string(),
        Some(c) => format!("generated at commit {c}"),
    };
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'\">\n<title>skim report</title><style>{CSS}</style></head><body>\n<h1>skim report</h1><p>{}</p>\n<nav><a href=\"#summary\">workspace</a><a href=\"#services\">services</a><a href=\"#modules\">modules</a><a href=\"#findings\">findings</a><a href=\"#entry-points\">entry points</a>{}</nav>\n{}\n{}\n{}\n{}\n{}\n{}\n<script type=\"application/json\" id=\"skim-data\">{}</script>\n<script>{}</script>\n</body></html>\n",
        esc(&generated),
        if d.blast.is_some() {
            "<a href=\"#blast\">blast</a>"
        } else {
            ""
        },
        summary(d),
        services(d),
        modules(d),
        findings(d),
        entry_points(d),
        blast(d),
        script_json(d),
        script()
    )
}
