//! Claim support through the binary: what a graph answer concludes carries a status that only gaps in the indexed facts
//! lower (a value read, an unresolved call, a depth limit, a tied route); a cited line or a high confidence never raise
//! it. CLI text and JSON and MCP text and structuredContent carry the same claims.

mod support;

use serde_json::{Value, json};
use skim::tmpdir::TmpDir;
use support::{Fixture, Mcp, skim, skim_env, write_file};

fn project(label: &str, files: &[(&str, &str)]) -> TmpDir {
    let root = TmpDir::canonical(label);
    write_file(&root, "package.json", "{}\n");
    for (f, t) in files {
        write_file(&root, f, t);
    }
    root
}

fn json(root: &std::path::Path, args: &[&str]) -> Value {
    let mut all = args.to_vec();
    all.push("--json");
    let r = skim(root, &all);
    serde_json::from_str(&r.stdout)
        .unwrap_or_else(|_| panic!("{args:?}: {} {}", r.stdout, r.stderr))
}

/// (section title start, status) of every claim of an envelope.
fn claims(v: &Value) -> Vec<(String, String)> {
    v["claims"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|c| {
                    (
                        c["section"].as_str().unwrap().to_string(),
                        c["status"].as_str().unwrap().to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn status_of(v: &Value, section: &str) -> Option<String> {
    claims(v)
        .into_iter()
        .find(|(s, _)| s.starts_with(section))
        .map(|(_, st)| st)
}

/// The line under a heading that starts with section in text.
fn section<'a>(text: &'a str, section: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut inside = false;
    for l in text.lines() {
        if let Some(h) = l.strip_prefix("## ") {
            inside = h.starts_with(section);
        } else if l == "Next:" {
            inside = false;
        } else if inside {
            out.push(l);
        }
    }
    out
}

const REGISTRY: [(&str, &str); 3] = [
    (
        "src/orphan.ts",
        "export function legacyExport(rows: string[]): string {\n  return rows.join(\";\");\n}\n\nexport function plain(x: number): number {\n  return x + 1;\n}\n",
    ),
    (
        "src/registry.ts",
        "import * as orphan from \"./orphan\";\n\nexport function runNamed(name: string, rows: string[]): unknown {\n  const table: Record<string, unknown> = orphan;\n  return (table[\"legacy\" + name] as (r: string[]) => string)(rows);\n}\n",
    ),
    (
        "src/use.ts",
        "import { plain } from \"./orphan\";\n\nexport function usePlain(): number {\n  return plain(1);\n}\n",
    ),
];

#[test]
fn no_callers_is_inconclusive_when_the_function_is_read_as_a_value_and_supported_otherwise() {
    let root = project("claims-absence", &REGISTRY);
    let read = json(&root, &["query", "callers", "src/orphan.ts:legacyExport"]);
    assert_eq!(status_of(&read, "Callers").as_deref(), Some("inconclusive"));
    let reasons = read["claims"][0]["reasons"].to_string();
    assert!(reasons.contains("src/registry.ts"), "{reasons}");
    // high confidence does not settle it: the value read is the gap
    assert_eq!(read["confidence"]["label"], "high");
    let text = skim(&root, &["query", "callers", "src/orphan.ts:legacyExport"]).stdout;
    let lines = section(&text, "Callers");
    assert!(lines[0].starts_with("status: inconclusive: "), "{text}");
    assert!(lines.contains(&"none in the project"), "{text}");
    // a valid citation of the function does not support the absence: context cites it and still says inconclusive
    let ctx = json(&root, &["context", "src/orphan.ts:legacyExport"]);
    assert_eq!(
        ctx["citations"][0]["lines"][0],
        "export function legacyExport(rows: string[]): string {"
    );
    assert_eq!(
        status_of(&ctx, "Callers").as_deref(),
        Some("inconclusive"),
        "{ctx}"
    );
    // a function only called by name has its callers, supported, with nothing in the text to doubt them
    let called = json(&root, &["query", "callers", "src/orphan.ts:plain"]);
    assert_eq!(status_of(&called, "Callers").as_deref(), Some("supported"));
    assert_eq!(called["claims"][0]["reasons"], json!([]));
    let text = skim(&root, &["query", "callers", "src/orphan.ts:plain"]).stdout;
    assert!(!text.contains("status:"), "{text}");
    assert!(text.contains("src/use.ts:usePlain"), "{text}");
}

#[test]
fn a_path_not_found_within_the_depth_is_inconclusive_and_one_searched_to_the_end_is_not() {
    let chain = "def run(p):\n    return a(p)\n\n\ndef a(p):\n    return b(p)\n\n\ndef b(p):\n    return persist(p)\n\n\ndef persist(p):\n    return p\n\n\ndef alone(p):\n    return p\n";
    let root = project("claims-path", &[("py/chain.py", chain)]);
    let cut = json(
        &root,
        &[
            "query",
            "path",
            "py/chain.py:run",
            "py/chain.py:persist",
            "--depth",
            "2",
        ],
    );
    assert_eq!(status_of(&cut, "Path").as_deref(), Some("inconclusive"));
    assert!(
        cut["claims"][0]["reasons"][0]
            .as_str()
            .unwrap()
            .contains("depth 2")
    );
    // searched to the end: no path is the answer
    let none = skim(
        &root,
        &["query", "path", "py/chain.py:alone", "py/chain.py:persist"],
    );
    assert!(none.stdout.contains("no call path"), "{}", none.stdout);
    assert!(!none.stdout.contains("status:"), "{}", none.stdout);
    let none = json(
        &root,
        &[
            "query",
            "path",
            "py/chain.py:alone",
            "py/chain.py:persist",
            "--depth",
            "12",
        ],
    );
    assert_eq!(status_of(&none, "Path").as_deref(), Some("supported"));
    // found: the path holds
    let found = json(
        &root,
        &["query", "path", "py/chain.py:run", "py/chain.py:persist"],
    );
    assert_eq!(status_of(&found, "Path").as_deref(), Some("supported"));
    assert_eq!(found["data"]["path"].as_array().unwrap().len(), 4);
}

#[test]
fn an_unresolved_call_leaves_callees_and_effects_partial_while_the_direct_effect_stays() {
    let svc = "import { Pool } from \"pg\";\nconst pool = new Pool();\n\nexport async function save(id: string, hook: any): Promise<void> {\n  await pool.query(\"INSERT INTO audit (id) VALUES ($1)\", [id]);\n  hook.after(id);\n}\n\nexport async function plainSave(id: string): Promise<void> {\n  await pool.query(\"INSERT INTO audit (id) VALUES ($1)\", [id]);\n}\n";
    let root = project("claims-effects", &[("src/svc.ts", svc)]);
    let ctx = json(&root, &["context", "src/svc.ts:save"]);
    let text = skim(&root, &["context", "src/svc.ts:save"]).stdout;
    // the direct write is shown whatever else is unknown, and what is open is said where
    let effects = section(&text, "Effects");
    assert!(
        effects
            .iter()
            .any(|l| l.contains("db-write") && l.contains("audit")),
        "{text}"
    );
    assert_eq!(
        effects[0],
        "status: partial: call hook.after in src/svc.ts:save at line 6 not resolved"
    );
    assert_eq!(
        status_of(&ctx, "Effects").as_deref(),
        Some("partial"),
        "{ctx}"
    );
    assert_eq!(
        status_of(&ctx, "Callees").as_deref(),
        Some("partial"),
        "{ctx}"
    );
    // without an unresolved call nothing is open
    let plain = json(&root, &["context", "src/svc.ts:plainSave"]);
    assert_eq!(
        status_of(&plain, "Effects").as_deref(),
        Some("supported"),
        "{plain}"
    );
    assert_eq!(
        status_of(&plain, "Callees").as_deref(),
        Some("supported"),
        "{plain}"
    );
}

#[test]
fn a_service_call_matching_two_routes_leaves_the_caller_partial() {
    let root = project(
        "claims-tie",
        &[
            (
                "skim.workspace.yaml",
                "projects:\n  - { name: front, path: front }\n  - { name: twin1, path: twin1 }\n  - { name: twin2, path: twin2 }\n",
            ),
            (
                "front/package.json",
                "{\"name\":\"front\",\"dependencies\":{\"axios\":\"1\"}}\n",
            ),
            (
                "front/src/api.ts",
                "import axios from \"axios\";\n\nexport async function either(): Promise<void> {\n  await axios.post(\"/dup\", {});\n}\n",
            ),
            ("twin1/pyproject.toml", "[project]\nname = \"twin1\"\n"),
            ("twin1/app/__init__.py", ""),
            (
                "twin1/app/main.py",
                "from fastapi import FastAPI\n\napp = FastAPI()\n\n\n@app.post(\"/dup\")\ndef dup_one(req: dict):\n    return {}\n",
            ),
            ("twin2/pyproject.toml", "[project]\nname = \"twin2\"\n"),
            ("twin2/app/__init__.py", ""),
            (
                "twin2/app/main.py",
                "from fastapi import FastAPI\n\napp = FastAPI()\n\n\n@app.post(\"/dup\")\ndef dup_two(req: dict):\n    return {}\n",
            ),
        ],
    );
    let v = json(&root, &["query", "callers", "twin1/app/main.py:dup_one"]);
    let callers: Vec<&str> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["target"].as_str().unwrap())
        .collect();
    // the caller stays listed; the tie is the open part
    assert!(callers.contains(&"front/src/api.ts:either"), "{v}");
    assert_eq!(status_of(&v, "Callers").as_deref(), Some("partial"), "{v}");
    assert!(
        v["claims"][0]["reasons"][0]
            .as_str()
            .unwrap()
            .contains("equally"),
        "{v}"
    );
}

#[test]
fn a_call_the_index_records_but_the_graph_lacks_contradicts_no_callers() {
    // indexed refs and edges disagree only in a damaged index: built here by deleting the edge from a copy
    let root = project("claims-contradicted", &REGISTRY);
    assert_eq!(skim(&root, &["index"]).code, 0);
    let db = root.join(".skim/skim.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "DELETE FROM edges WHERE to_id = 'src/orphan.ts#plain' AND kind = 'calls'",
        [],
    )
    .unwrap();
    drop(conn);
    let v = json(&root, &["query", "callers", "src/orphan.ts:plain"]);
    assert_eq!(v["data"], json!([]), "{v}");
    assert_eq!(
        status_of(&v, "Callers").as_deref(),
        Some("contradicted"),
        "{v}"
    );
    let text = skim(&root, &["query", "callers", "src/orphan.ts:plain"]).stdout;
    assert!(
        section(&text, "Callers")[0]
            .starts_with("status: contradicted: the index records a call from src/use.ts:usePlain"),
        "{text}"
    );
}

/// The idempotency finding of a route whose delivery the call into the helper does not match (a spread): the guard in
/// the helper is not credited, so the missing guard is reported, and what the rule could not see makes it inconclusive.
#[test]
fn a_finding_whose_rule_could_not_match_the_delivery_is_inconclusive_and_its_peers_are_not() {
    let fx = Fixture::new("app");
    let helper = "declare function randomUUID(): string;\nasync function processEvent(eventId: string, amount: number) {\n  const seen = await prisma.payment.findUnique({ where: { eventId } });\n  if (seen) return;\n  await prisma.payment.create({ data: { id: eventId, eventId, amountCents: amount } });\n}\nwebhooksRouter.post(\"/webhooks/fresh\", async (req: Request, res: Response) => {\n  const event = req.body as StripeEvent;\n  await processEvent(randomUUID(), event.data.amount);\n  return res.status(200).send();\n});\nwebhooksRouter.post(\"/webhooks/spread\", async (req: Request, res: Response) => {\n  const event = req.body as StripeEvent;\n  await processEvent(...([event.id, event.data.amount] as [string, number]));\n  return res.status(200).send();\n});\n";
    let p = fx.root.join("src/routes/webhooks.ts");
    let text = std::fs::read_to_string(&p).unwrap();
    std::fs::write(&p, format!("{text}{helper}")).unwrap();
    let r = skim(&fx.root, &["check", "--rule", "idempotency", "--json"]);
    let v: Value =
        serde_json::from_str(&r.stdout).unwrap_or_else(|_| panic!("{} {}", r.stdout, r.stderr));
    let route = |f: &Value| {
        f["evidence"]["entryPoint"]["detail"]
            .as_str()
            .unwrap_or("")
            .to_string()
    };
    let findings = v["data"]["findings"].as_array().unwrap();
    let spread = findings
        .iter()
        .find(|f| route(f).ends_with("/webhooks/spread"))
        .expect("spread finding");
    let fresh = findings
        .iter()
        .find(|f| route(f).ends_with("/webhooks/fresh"))
        .expect("fresh finding");
    assert_ne!(spread["evidence"]["uncertainty"], json!([]));
    assert_eq!(fresh["evidence"]["uncertainty"], json!([]));
    // one claim per finding section, in order: the spread one is inconclusive, the fresh one supported
    let claims = v["claims"].as_array().unwrap();
    assert_eq!(claims.len(), findings.len());
    let status = |f: &Value| {
        let i = findings.iter().position(|x| x == f).unwrap();
        claims[i]["status"].as_str().unwrap().to_string()
    };
    assert_eq!(
        (status(spread), status(fresh)),
        ("inconclusive".into(), "supported".into())
    );
    // the status changes no finding, risk or exit code: an error finding fails check either way
    assert_eq!(spread["severity"], "error");
    assert_eq!(r.code, 1, "{}", r.stderr);
    let text = skim(&fx.root, &["check", "--rule", "idempotency"]).stdout;
    assert!(text.contains("status: inconclusive: the call into src/routes/webhooks.ts:processEvent does not match its arguments"), "{text}");
}

/// A delivery's idempotency key guards a write only when it reaches the write: passed to a helper that writes with it,
/// it does; passed to one that ignores it, the write is unguarded and the finding says where the key stopped.
#[test]
fn an_idempotency_key_guards_only_the_write_it_reaches() {
    let fx = Fixture::new("app");
    let routes = "async function saveIgnoring(key: string, amount: number) {\n  await prisma.payment.create({ data: { id: \"fixed\", eventId: \"fixed\", amountCents: amount } });\n}\nasync function saveKeyed(key: string, amount: number) {\n  await prisma.payment.create({ data: { id: key, eventId: key, amountCents: amount } });\n}\nwebhooksRouter.post(\"/webhooks/dropped\", async (req: Request, res: Response) => {\n  const event = req.body as StripeEvent;\n  const idempotencyKey = req.header(\"idempotency-key\");\n  await saveIgnoring(idempotencyKey, event.data.amount);\n  return res.status(200).send();\n});\nwebhooksRouter.post(\"/webhooks/passed\", async (req: Request, res: Response) => {\n  const event = req.body as StripeEvent;\n  const idempotencyKey = req.header(\"idempotency-key\");\n  await saveKeyed(idempotencyKey, event.data.amount);\n  return res.status(200).send();\n});\n";
    let p = fx.root.join("src/routes/webhooks.ts");
    let text = std::fs::read_to_string(&p).unwrap();
    std::fs::write(&p, format!("{text}{routes}")).unwrap();
    let v = json(&fx.root, &["check", "--rule", "idempotency"]);
    let findings = v["data"]["findings"].as_array().unwrap();
    let on = |route: &str| {
        findings.iter().find(|f| {
            f["evidence"]["entryPoint"]["detail"]
                .as_str()
                .unwrap_or("")
                .ends_with(route)
        })
    };
    assert!(on("/webhooks/passed").is_none(), "{v}");
    let dropped = on("/webhooks/dropped").expect("dropped finding");
    assert_eq!(dropped["severity"], "error");
    assert!(
        dropped["evidence"]["rejected"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("idempotencyKey from the delivery does not reach the db-write insert"),
        "{dropped}"
    );
    let i = findings.iter().position(|f| f == dropped).unwrap();
    assert_eq!(v["claims"][i]["status"], "supported", "{v}");
}

/// An index whose file hashes match but whose locations do not (damaged here in a copy): a symbol the text does not
/// declare where the index places it is shown nowhere, and a call or effect placed outside its symbol contradicts the
/// answer instead of being supported.
#[test]
fn locations_the_text_does_not_hold_are_never_supported() {
    let root = project("claims-misplaced", &REGISTRY);
    assert_eq!(skim(&root, &["index"]).code, 0);
    let damage = |sql: &str| {
        let conn = rusqlite::Connection::open(root.join(".skim/skim.db")).unwrap();
        conn.execute(sql, []).unwrap();
    };
    damage(
        "UPDATE edges SET prov_start_line = 1, prov_end_line = 1 WHERE to_id = 'src/orphan.ts#plain' AND kind = 'calls'",
    );
    let v = json(&root, &["query", "callers", "src/orphan.ts:plain"]);
    assert_eq!(
        status_of(&v, "Callers").as_deref(),
        Some("contradicted"),
        "{v}"
    );
    let text = skim(&root, &["query", "callers", "src/orphan.ts:plain"]).stdout;
    assert!(
        section(&text, "Callers")[0]
            .starts_with("status: contradicted: the index places a call of src/use.ts:usePlain at src/use.ts:1, outside it"),
        "{text}"
    );
    damage("UPDATE symbols SET start_line = 1, end_line = 3 WHERE id = 'src/orphan.ts#plain'");
    let r = skim(&root, &["context", "src/orphan.ts:plain"]);
    assert_ne!(r.code, 0, "{}", r.stdout);
    assert!(r.stdout.is_empty(), "{}", r.stdout);
    assert!(
        r.stderr.contains("the index places src/orphan.ts:plain at src/orphan.ts:1-3, where the text does not declare it"),
        "{}",
        r.stderr
    );
}

#[test]
fn an_effect_placed_outside_its_symbol_contradicts_the_effects() {
    let fx = Fixture::new("app");
    assert_eq!(skim(&fx.root, &["index"]).code, 0);
    let conn = rusqlite::Connection::open(fx.root.join(".skim/skim.db")).unwrap();
    let moved = conn
        .execute(
            "UPDATE effects SET start_line = 1, end_line = 1, prov_start_line = 1, prov_end_line = 1 WHERE symbol_id = 'src/db.ts#saveOrder'",
            [],
        )
        .unwrap();
    assert!(moved > 0);
    drop(conn);
    let v = json(&fx.root, &["context", "src/db.ts:saveOrder"]);
    assert_eq!(
        status_of(&v, "Effects").as_deref(),
        Some("contradicted"),
        "{v}"
    );
}

/// TypeScript ends a line at U+2028 and at a lone carriage return as well as at a line feed: the cited lines, the flow
/// and the index count the same lines.
#[test]
fn ecmascript_line_terminators_cite_the_lines_the_index_counts() {
    let root = project(
        "claims-ecma-lines",
        &[
            (
                "src/ls.ts",
                "const note = \"a\u{2028}b\";\nexport function first(x: number): number {\n  return x + 1;\n}\n",
            ),
            (
                "src/cr.ts",
                "// a\rb\nexport function third(x: number): number {\n  return x;\n}\n",
            ),
        ],
    );
    for (target, name) in [("src/ls.ts:first", "first"), ("src/cr.ts:third", "third")] {
        let text = skim(&root, &["context", target]).stdout;
        assert!(
            text.contains(&format!(
                "\n3| export function {name}(x: number): number {{\n"
            )),
            "{text}"
        );
        assert!(
            text.contains(&format!("entry L3: export function {name}")),
            "{text}"
        );
    }
}

#[test]
fn radar_breaks_on_precise_facts_are_supported_and_a_system1_outage_changes_no_status() {
    let root = TmpDir::canonical("claims-radar");
    support::radar_jobs_ts(&root);
    let plain = json(&root, &["radar"]);
    let statuses = |v: &Value| -> Vec<(String, String, String)> {
        v["data"]["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["kind"].as_str().unwrap().to_string(),
                    c["target"].as_str().unwrap().to_string(),
                    c["status"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };
    assert_eq!(
        statuses(&plain),
        [
            (
                "call-option".into(),
                "src/server.ts:noTimeout".into(),
                "supported".into()
            ),
            (
                "guard".into(),
                "src/server.ts:unguarded".into(),
                "supported".into()
            ),
        ]
    );
    let text = skim(&root, &["radar"]).stdout;
    assert_eq!(text.matches("\n  status: supported").count(), 2, "{text}");
    // a model endpoint that refuses every request: the static claims and their status stay as they were
    let down = support::server(|_| {
        (
            503,
            "{\"detail\":{\"error_type\":\"overloaded\",\"message\":\"busy\"}}".into(),
        )
    });
    let env = [
        ("SKIM_SYSTEM1_ENDPOINT", down.url.as_str()),
        ("SKIM_SYSTEM1_MODEL", "subq-snap-1.3"),
    ];
    let r = skim_env(&root, &["radar", "--json", "--system1", "subq"], &env);
    let v: Value =
        serde_json::from_str(&r.stdout).unwrap_or_else(|_| panic!("{} {}", r.stdout, r.stderr));
    assert_eq!(statuses(&v), statuses(&plain));
    for c in v["data"]["candidates"].as_array().unwrap() {
        assert_eq!(c["decision"]["status"], "failed", "{c}");
    }
}

#[test]
fn cli_and_mcp_carry_the_same_claims() {
    let root = project("claims-mcp", &REGISTRY);
    let cli = json(&root, &["query", "callers", "src/orphan.ts:legacyExport"]);
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    let a = mcp.call(
        "skim_trace",
        json!({"mode": "callers", "target": "src/orphan.ts:legacyExport"}),
    );
    assert_eq!(a["result"]["structuredContent"]["claims"], cli["claims"]);
    let text = Mcp::text(&a);
    assert!(
        section(&text, "Callers")[0].starts_with("status: inconclusive: "),
        "{text}"
    );
    mcp.finish();
}
