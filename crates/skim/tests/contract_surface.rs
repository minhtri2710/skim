//! The contract and surface views over the two-service workspace fixture (orders in TypeScript, payments in Python):
//! routes served and declared, routes called across services, topics, tables, unknown apart from absent, a bounded
//! answer, and the same data through the CLI and MCP.

mod support;

use serde_json::{Value, json};
use support::{Fixture, Mcp, skim, write_file};

fn data(root: &std::path::Path, args: &[&str]) -> Value {
    let mut all = args.to_vec();
    all.push("--json");
    let r = skim(root, &all);
    assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
    serde_json::from_str(&r.stdout).unwrap()
}

fn service<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["data"]["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["service"] == name)
        .unwrap_or_else(|| panic!("no service {name}: {v}"))
}

fn items(v: &Value) -> Vec<Value> {
    v["items"].as_array().unwrap().clone()
}

fn texts(v: &Value) -> Vec<String> {
    items(v)
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn surface_lists_what_each_service_serves_calls_publishes_and_what_stays_unknown() {
    let fx = Fixture::new("workspace");
    fx.commit_all();
    let v = data(&fx.root, &["surface"]);
    assert_eq!(v["title"], "surface: 2 services");
    let payments = service(&v, "payments");
    // a route served in code and declared in openapi.yaml is one route; a declared route nobody handles is unknown
    assert_eq!(
        items(&payments["serves"]),
        [
            json!({"method": "POST", "path": "/payments", "handlers": ["payments/app/main.py:create_payment"], "declaredAt": "payments/openapi.yaml:7", "deprecated": false}),
            json!({"method": "POST", "path": "/payments/{}/refund", "handlers": [], "declaredAt": "payments/openapi.yaml:18", "deprecated": true}),
        ]
    );
    assert_eq!(
        texts(&payments["unknown"]),
        [
            "queue-consume with a topic not read from source at payments/app/consumer.py:5 (payments/app/consumer.py:run)",
            "POST /payments/{}/refund declared at payments/openapi.yaml:18 has no handler indexed",
        ]
    );
    let orders = service(&v, "orders");
    let calls: Vec<(String, String)> = items(&orders["callsRoutes"])
        .iter()
        .map(|c| {
            (
                c["from"].as_str().unwrap().into(),
                c["route"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(
        calls,
        [
            (
                "orders/src/payments.ts:charge".to_string(),
                "payments POST /payments".to_string()
            ),
            (
                "orders/src/payments.ts:refund".to_string(),
                "payments POST /payments/{}/refund".to_string()
            ),
        ]
    );
    // a call to a host of the payments service with no matching route is unknown, not dropped
    assert_eq!(
        texts(&orders["unknown"]),
        [
            "http post http://payments.internal/v2/captures/${paymentId} at orders/src/payments.ts:13 (orders/src/payments.ts:captureV2): no indexed route matches"
        ]
    );
    assert_eq!(
        items(&orders["publishes"]),
        [
            json!({"topic": "orders.created", "publishers": ["orders/src/events.ts:publishOrderCreated"], "consumers": ["payments/app/consumer.py:run"]})
        ]
    );
    assert_eq!(
        items(&orders["consumes"]),
        [
            json!({"topic": "payments.captured", "consumers": ["orders/src/events.ts:startCaptureConsumer.callback@14"], "publishers": ["payments/app/main.py:create_payment"]})
        ]
    );
    for s in [orders, payments] {
        assert_eq!(
            items(&s["tables"]),
            [json!({"table": "audit_log", "operations": ["db-write insert"], "callSites": 1})]
        );
    }
    // absent is said as absent: payments calls no route
    assert_eq!(payments["callsRoutes"]["total"], 0);
    let text = skim(&fx.root, &["surface"]).stdout;
    assert!(
        text.contains(
            "## payments: calls routes (0)
none indexed
"
        ),
        "{text}"
    );
    // a topic published with no consumer and one consumed with no publisher are unknown
    write_file(
        &fx.root,
        "orders/src/audit.ts",
        "import { Kafka } from \"kafka-lite\";\n\nconst kafka = new Kafka({ clientId: \"audit\", brokers: [\"kafka:9092\"] });\nconst producer = kafka.producer();\n\nexport async function publishAudited(id: string): Promise<void> {\n  await producer.send({ topic: \"orders.audited\", messages: [{ key: id, value: id }] });\n}\n\nexport async function startRefundConsumer(): Promise<void> {\n  const consumer = kafka.consumer({ groupId: \"audit\" });\n  await consumer.subscribe({ topic: \"refunds.done\" });\n  await consumer.run({ eachMessage: async ({ message }) => { console.log(message.value); } });\n}\n",
    );
    // in one function with two calls, only the call no route matches is unknown
    write_file(
        &fx.root,
        "orders/src/two.ts",
        "export async function chargeThenCapture(id: string): Promise<void> {\n  await fetch(\"http://payments.internal/payments\", { method: \"POST\" });\n  await fetch(`http://payments.internal/v3/none/${id}`, { method: \"POST\" });\n}\n",
    );
    let more = data(&fx.root, &["surface", "--scope", "orders"]);
    let unknown = texts(&service(&more, "orders")["unknown"]);
    for want in [
        "http post http://payments.internal/v3/none/${id} at orders/src/two.ts:3 (orders/src/two.ts:chargeThenCapture): no indexed route matches",
        "topic orders.audited: no consumer indexed (published by orders/src/audit.ts:publishAudited)",
        "topic refunds.done: no publisher indexed (consumed by orders/src/audit.ts:startRefundConsumer.callback@13)",
    ] {
        assert!(unknown.iter().any(|u| u == want), "{want}: {unknown:?}");
    }
    let scoped = data(&fx.root, &["surface", "--scope", "payments"]);
    assert_eq!(scoped["data"]["services"].as_array().unwrap().len(), 1);
    let bounded = skim(&fx.root, &["surface", "--budget", "120"]).stdout;
    assert!(bounded.len() / 4 <= 140, "{bounded}");
    assert!(
        bounded.contains("compacted to fit a budget of 120 tokens"),
        "{bounded}"
    );
}

#[test]
fn contract_follows_effects_entry_points_callers_and_impact_across_services() {
    let fx = Fixture::new("workspace");
    fx.commit_all();
    let v = data(&fx.root, &["contract", "create_payment"]);
    let d = &v["data"];
    assert_eq!(
        v["title"],
        "contract of payments/app/main.py:create_payment"
    );
    assert_eq!(d["service"], "payments");
    assert_eq!(d["entryPoints"], json!(["http POST /payments"]));
    assert_eq!(
        texts(&d["effects"]),
        [
            "own: db-write insert audit_log",
            "own: queue-publish publish payments.captured"
        ]
    );
    assert_eq!(d["nonIdempotentEffects"], 2);
    // the orders route reaches it through the HTTP call in charge
    assert_eq!(
        texts(&d["reachedFrom"]),
        ["http POST /orders  -> orders/src/orders.ts:createOrder (depth 2)"]
    );
    assert_eq!(d["impact"]["otherServices"], json!(["orders"]));
    assert_eq!(
        texts(&d["callers"]),
        [
            "orders/src/payments.ts:charge",
            "payments/app/main.py:<module>"
        ]
    );
    assert_eq!(
        texts(&d["calls"]),
        ["orders/src/events.ts:startCaptureConsumer.callback@14 (across publishes-to at line 14)"]
    );
    // no test file in the fixture: whether tests reach it is unknown, not "none"
    assert_eq!(d["tests"]["indexedTestFiles"], 0);
    assert_eq!(
        texts(&d["unknown"]),
        ["tests: no indexed file matches testFiles, so whether tests reach it is not known"]
    );
    let printed = skim(&fx.root, &["contract", "create_payment"]).stdout;
    assert!(
        printed.ends_with("  skim surface --scope=payments\n"),
        "{printed}"
    );
    // with a test file that calls it, the test is listed and nothing is unknown
    write_file(
        &fx.root,
        "orders/src/orders.test.ts",
        "import { charge } from \"./payments\";\n\nexport async function chargesTwice(): Promise<void> {\n  await charge(\"a\", 1);\n}\n",
    );
    let c = data(&fx.root, &["contract", "orders/src/payments.ts:charge"]);
    assert_eq!(
        texts(&c["data"]["tests"]["reaching"]),
        ["orders/src/orders.test.ts:chargesTwice (depth 1)"]
    );
    assert!(texts(&c["data"]["unknown"]).is_empty(), "{}", c["data"]);
    assert_eq!(
        items(&c["data"]["external"]),
        [json!({"module": "global", "names": ["JSON.stringify", "fetch"]})]
    );
    // an effect whose topic is not read from source is unknown in the contract too
    let run = data(&fx.root, &["contract", "payments/app/consumer.py:run"]);
    assert_eq!(
        texts(&run["data"]["unknown"])[0],
        "queue-consume consume ? (idempotent) with a target not read from source in payments/app/consumer.py:run"
    );
    let e = skim(&fx.root, &["contract", "nope_nothing"]);
    assert_eq!(e.code, 2);
    assert!(
        e.stderr
            .starts_with("skim: invalid target \"nope_nothing\""),
        "{}",
        e.stderr
    );
}

#[test]
fn mcp_trace_serves_the_same_contract_and_surface_as_the_cli() {
    let fx = Fixture::new("workspace");
    fx.commit_all();
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    for (args, cli) in [
        (
            json!({"mode": "contract", "target": "create_payment"}),
            vec!["contract", "create_payment"],
        ),
        (json!({"mode": "surface"}), vec!["surface"]),
        (
            json!({"mode": "surface", "target": "orders"}),
            vec!["surface", "--scope", "orders"],
        ),
    ] {
        let served = mcp.call("skim_trace", args.clone());
        assert!(!Mcp::is_error(&served), "{args}: {}", Mcp::text(&served));
        let printed = data(&fx.root, &cli);
        for key in ["title", "caveats", "data"] {
            assert_eq!(
                served["result"]["structuredContent"][key], printed[key],
                "{args} {key}"
            );
        }
    }
    let e = mcp.call("skim_trace", json!({"mode": "contract"}));
    assert!(Mcp::is_error(&e));
    assert_eq!(
        Mcp::text(&e),
        "error: mode=contract needs a target (a symbol)"
    );
    mcp.finish();
}

/// Four services in a chain front -> bill -> ledger -> bill (a cycle), a service serving the same route path with no
/// caller (unrelated), and two services serving one path a call cannot tell apart (ambiguous).
const CHAIN: &[(&str, &str)] = &[
    ("bill/app/__init__.py", ""),
    (
        "bill/app/main.py",
        "import requests\nfrom fastapi import FastAPI\n\napp = FastAPI()\n\n\n@app.post(\"/bills\")\ndef create_bill(req: dict):\n    post_entry(req)\n    return {}\n\n\ndef post_entry(req):\n    requests.post(\"http://ledger.internal/entries\", json=req)\n",
    ),
    ("bill/pyproject.toml", "[project]\nname = \"bill\"\n"),
    (
        "front/package.json",
        "{\"name\":\"front\",\"private\":true}",
    ),
    (
        "front/src/api.ts",
        "export async function pay(id: string): Promise<void> {\n  await fetch(\"http://bill.internal/bills\", { method: \"POST\", body: id });\n}\n\nexport async function either(): Promise<void> {\n  await fetch(\"http://shared.local/dup\", { method: \"POST\" });\n}\n",
    ),
    (
        "front/src/main.ts",
        "import { pay, either } from \"./api\";\n\nexport async function checkout(id: string): Promise<void> {\n  await pay(id);\n}\n\nexport async function top(id: string): Promise<void> {\n  await checkout(id);\n  await either();\n}\n",
    ),
    (
        "front/tsconfig.json",
        "{\"compilerOptions\":{\"strict\":true,\"target\":\"ES2022\",\"lib\":[\"es2022\",\"dom\"]}}",
    ),
    ("idle/app/__init__.py", ""),
    (
        "idle/app/main.py",
        "from fastapi import FastAPI\n\napp = FastAPI()\n\n\n@app.post(\"/entries\")\ndef idle_entries(req: dict):\n    return {}\n",
    ),
    ("idle/pyproject.toml", "[project]\nname = \"idle\"\n"),
    ("ledger/app/__init__.py", ""),
    (
        "ledger/app/main.py",
        "import requests\nfrom fastapi import FastAPI\n\napp = FastAPI()\n\n\n@app.post(\"/entries\")\ndef add_entry(req: dict):\n    notify_bill(req)\n    return {}\n\n\ndef notify_bill(req):\n    requests.post(\"http://bill.internal/bills\", json=req)\n",
    ),
    ("ledger/pyproject.toml", "[project]\nname = \"ledger\"\n"),
    (
        "skim.workspace.yaml",
        "projects:\n  - { name: front, path: front }\n  - { name: bill, path: bill }\n  - { name: ledger, path: ledger }\n  - { name: idle, path: idle }\n  - { name: twin1, path: twin1 }\n  - { name: twin2, path: twin2 }\nservices:\n  bill: [bill.internal]\n  ledger: [ledger.internal]\n",
    ),
    ("twin1/app/__init__.py", ""),
    (
        "twin1/app/main.py",
        "from fastapi import FastAPI\n\napp = FastAPI()\n\n\n@app.post(\"/dup\")\ndef dup_one(req: dict):\n    return {}\n",
    ),
    ("twin1/pyproject.toml", "[project]\nname = \"twin1\"\n"),
    ("twin2/app/__init__.py", ""),
    (
        "twin2/app/main.py",
        "from fastapi import FastAPI\n\napp = FastAPI()\n\n\n@app.post(\"/dup\")\ndef dup_two(req: dict):\n    return {}\n",
    ),
    ("twin2/pyproject.toml", "[project]\nname = \"twin2\"\n"),
];

fn chain(label: &str) -> skim::tmpdir::TmpDir {
    let root = skim::tmpdir::TmpDir::canonical(label);
    for (path, text) in CHAIN {
        write_file(&root, path, text);
    }
    let run = skim(&root, &["index"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    root
}

/// (target, depth, via kind, via line) of each item of a callers query or a backward slice.
fn steps(v: &Value, list: &str) -> Vec<(String, u64, String, u64)> {
    v["data"]
        .as_array()
        .or_else(|| v["data"][list].as_array())
        .unwrap()
        .iter()
        .filter(|x| !x["via"].is_null())
        .map(|x| {
            (
                x["target"].as_str().unwrap().to_string(),
                x["depth"].as_u64().unwrap(),
                x["via"]["kind"].as_str().unwrap().to_string(),
                x["via"]["line"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn callers_callees_and_paths_follow_the_service_links_a_backward_slice_follows() {
    let root = chain("chain-follow");
    let callers = |t: &str, depth: &str| data(&root, &["query", "callers", t, "--depth", depth]);
    let names = |v: &Value| -> Vec<String> { steps(v, "").into_iter().map(|s| s.0).collect() };
    let entry = "ledger/app/main.py:add_entry";
    let link = |t: &str, line: u64| (t.to_string(), 1, "calls-route".to_string(), line);
    // depth 1: the caller in another service, through the route its URL names
    assert_eq!(
        steps(&callers(entry, "1"), ""),
        [
            link("bill/app/main.py:post_entry", 14),
            (
                "ledger/app/main.py:<module>".into(),
                1,
                "handles-route".into(),
                8
            )
        ]
    );
    // depth 2 and 3: within bill, then across the next link into front and back from ledger (the cycle ends there)
    assert_eq!(
        names(&callers(entry, "2")),
        [
            "bill/app/main.py:post_entry",
            "ledger/app/main.py:<module>",
            "bill/app/main.py:create_bill"
        ]
    );
    let deep = callers(entry, "3");
    assert_eq!(
        names(&deep),
        [
            "bill/app/main.py:post_entry",
            "ledger/app/main.py:<module>",
            "bill/app/main.py:create_bill",
            "bill/app/main.py:<module>",
            "front/src/api.ts:pay",
            "ledger/app/main.py:notify_bill"
        ]
    );
    // every step the backward slice takes is the same step, at the same depth, in the callers query
    let slice = data(&root, &["slice", entry, "--backward", "--depth", "3"]);
    let sliced = steps(&slice, "entries");
    assert_eq!(sliced.len(), 5, "{sliced:?}");
    let queried = steps(&deep, "");
    for s in &sliced {
        assert!(queried.contains(s), "{s:?} not in {queried:?}");
    }
    // the printed line says the step crosses a service and where, with the link's confidence
    let printed = skim(&root, &["query", "callers", entry]).stdout;
    assert!(
        printed.contains(
            "bill/app/main.py:post_entry  [function] via calls-route (service link) at bill/app/main.py:14 [1]"
        ),
        "{printed}"
    );
    // a service serving the same path that no call names is not a caller, and has none
    assert!(!names(&deep).iter().any(|n| n.starts_with("idle/")));
    assert_eq!(
        names(&callers("idle/app/main.py:idle_entries", "3")),
        ["idle/app/main.py:<module>"]
    );
    // a call two services may serve reaches both, each at the split confidence, never as certain
    let twin = skim(&root, &["query", "callers", "twin1/app/main.py:dup_one"]).stdout;
    assert!(
        twin.contains("front/src/api.ts:either  [function] via calls-route (service link) at front/src/api.ts:6 [0.3]"),
        "{twin}"
    );
    // callees cross the same links forward, and the cycle bill -> ledger -> bill lists each symbol once
    let callees = data(
        &root,
        &["query", "callees", "front/src/main.ts:top", "--depth", "6"],
    );
    let mut reached = names(&callees);
    let all = reached.len();
    reached.sort();
    reached.dedup();
    assert_eq!(reached.len(), all);
    assert!(reached.contains(&"ledger/app/main.py:notify_bill".to_string()));
    // a path crosses them too, and says where
    let path = skim(&root, &["query", "path", "front/src/main.ts:top", entry]);
    assert_eq!(path.code, 0, "{}", path.stdout);
    assert!(
        path.stdout.contains(
            "-> bill/app/main.py:create_bill  via calls-route (service link) at front/src/api.ts:2 [1]"
        ),
        "{}",
        path.stdout
    );
    // context lists the direct callers in other services
    let context = data(&root, &["context", "bill/app/main.py:create_bill"]);
    let direct: Vec<&str> = context["data"]["callers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["target"].as_str().unwrap())
        .collect();
    assert_eq!(
        direct,
        [
            "bill/app/main.py:<module>",
            "front/src/api.ts:pay",
            "ledger/app/main.py:notify_bill"
        ]
    );
}

#[test]
fn a_step_across_a_service_link_names_its_route_confidence_and_the_routes_it_ties_with() {
    let root = chain("chain-ties");
    let query = |args: &[&str]| data(&root, args)["data"].clone();
    let hit = |v: &Value, t: &str| -> Value {
        v.as_array()
            .unwrap()
            .iter()
            .find(|h| h["target"] == t)
            .unwrap_or_else(|| panic!("no {t}: {v}"))
            .clone()
    };
    let tie = |endpoint: &str, other: &str| {
        json!({"kind": "calls-route", "line": 6, "dispatch": false, "file": "front/src/api.ts", "source": "type",
            "confidence": 0.3, "link": true, "endpoint": endpoint, "alsoMatches": [other]})
    };
    // an ambiguous call reaches both services, each step saying which route it took, which it ties with, and how sure
    for (handler, mine, other) in [
        (
            "twin1/app/main.py:dup_one",
            "twin1 POST /dup",
            "twin2 POST /dup",
        ),
        (
            "twin2/app/main.py:dup_two",
            "twin2 POST /dup",
            "twin1 POST /dup",
        ),
    ] {
        let callers = query(&["query", "callers", handler, "--depth", "2"]);
        let either = hit(&callers, "front/src/api.ts:either");
        assert_eq!(either["via"], tie(mine, other));
        assert_eq!(either["confidence"], 0.3);
        let mut step = tie(mine, other);
        step["target"] = json!("front/src/api.ts:either");
        assert_eq!(either["links"], json!([step]));
        // one more hop is a plain call, but its path still went through the ambiguous link
        let top = hit(&callers, "front/src/main.ts:top");
        assert_eq!(
            (top["depth"].as_u64(), top["via"]["link"].as_bool()),
            (Some(2), Some(false))
        );
        assert_eq!(top["confidence"], 0.3);
        assert_eq!(top["links"], either["links"]);
        let printed = skim(&root, &["query", "callers", handler, "--depth", "2"]).stdout;
        assert!(
            printed.contains(&format!(
                "  front/src/main.ts:top  [function] via calls at line 9  (path confidence 0.3 through calls-route (service link) at front/src/api.ts:6 [0.3] to {mine}, also matches {other} reaching front/src/api.ts:either)"
            )),
            "{printed}"
        );
    }
    // forward, the same call is one step into each handler
    let callees = query(&["query", "callees", "front/src/api.ts:either"]);
    assert_eq!(
        hit(&callees, "twin1/app/main.py:dup_one")["via"],
        tie("twin1 POST /dup", "twin2 POST /dup")
    );
    assert_eq!(
        hit(&callees, "twin2/app/main.py:dup_two")["via"],
        tie("twin2 POST /dup", "twin1 POST /dup")
    );
    // a route only one service serves is certain and ties with nothing
    let unique = hit(
        &query(&["query", "callers", "bill/app/main.py:create_bill"]),
        "front/src/api.ts:pay",
    );
    assert_eq!(
        unique["via"],
        json!({"kind": "calls-route", "line": 2, "dispatch": false, "file": "front/src/api.ts", "source": "type",
            "confidence": 1, "link": true, "endpoint": "bill POST /bills", "alsoMatches": []})
    );
    // a call inside one service is no link
    let local = hit(
        &query(&["query", "callers", "front/src/api.ts:pay"]),
        "front/src/main.ts:checkout",
    );
    assert_eq!(
        local,
        json!({"target": "front/src/main.ts:checkout", "kind": "function", "depth": 1,
            "via": {"kind": "calls", "line": 4, "dispatch": false, "file": "front/src/main.ts", "source": "type", "confidence": 1, "link": false},
            "path": ["front/src/api.ts:pay", "front/src/main.ts:checkout"], "confidence": 1, "links": [], "changed": false})
    );
    // a path through the ambiguous link carries it and its confidence; a path within a service has none
    let path = data(
        &root,
        &[
            "query",
            "path",
            "front/src/main.ts:top",
            "twin2/app/main.py:dup_two",
        ],
    );
    assert_eq!(
        path["data"]["path"],
        json!([
            "front/src/main.ts:top",
            "front/src/api.ts:either",
            "twin2/app/main.py:dup_two"
        ])
    );
    assert_eq!(path["data"]["confidence"], 0.3);
    let links = path["data"]["links"].as_array().unwrap();
    assert_eq!(
        (links.len(), &links[0]["target"], &links[0]["alsoMatches"]),
        (
            1,
            &json!("twin2/app/main.py:dup_two"),
            &json!(["twin1 POST /dup"])
        )
    );
    let printed = skim(
        &root,
        &[
            "query",
            "path",
            "front/src/main.ts:top",
            "twin2/app/main.py:dup_two",
        ],
    )
    .stdout;
    assert!(
        printed.contains("path confidence 0.3: 1 service link on the way"),
        "{printed}"
    );
    let within = data(
        &root,
        &[
            "query",
            "path",
            "front/src/main.ts:top",
            "front/src/api.ts:pay",
        ],
    );
    assert_eq!(
        (&within["data"]["confidence"], &within["data"]["links"]),
        (&json!(1), &json!([]))
    );
    // context lists the ambiguous caller with the same step
    let context = data(&root, &["context", "twin1/app/main.py:dup_one"]);
    assert_eq!(
        hit(&context["data"]["callers"], "front/src/api.ts:either")["via"],
        tie("twin1 POST /dup", "twin2 POST /dup")
    );
    // MCP serves the same structured data
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    for (args, cli) in [
        (
            json!({"mode": "callers", "target": "twin1/app/main.py:dup_one", "depth": 2}),
            vec![
                "query",
                "callers",
                "twin1/app/main.py:dup_one",
                "--depth",
                "2",
            ],
        ),
        (
            json!({"mode": "path", "target": "front/src/main.ts:top", "to": "twin2/app/main.py:dup_two"}),
            vec![
                "query",
                "path",
                "front/src/main.ts:top",
                "twin2/app/main.py:dup_two",
            ],
        ),
    ] {
        let served = mcp.call("skim_trace", args.clone());
        assert!(!Mcp::is_error(&served), "{args}: {}", Mcp::text(&served));
        assert_eq!(
            served["result"]["structuredContent"]["data"],
            data(&root, &cli)["data"],
            "{args}"
        );
    }
    mcp.finish();
}

#[test]
fn a_changed_or_removed_service_call_drops_its_callers() {
    let root = chain("chain-change");
    let entry = "ledger/app/main.py:add_entry";
    let callers = |root: &std::path::Path| -> Vec<String> {
        steps(
            &data(root, &["query", "callers", entry, "--depth", "3"]),
            "",
        )
        .into_iter()
        .map(|s| s.0)
        .collect()
    };
    assert!(callers(&root).contains(&"front/src/api.ts:pay".to_string()));
    // bill now posts to a path ledger does not serve: the link, and everything behind it, is gone
    write_file(
        &root,
        "bill/app/main.py",
        &CHAIN
            .iter()
            .find(|f| f.0 == "bill/app/main.py")
            .unwrap()
            .1
            .replace("/entries", "/other"),
    );
    assert_eq!(skim(&root, &["index"]).code, 0);
    assert_eq!(callers(&root), ["ledger/app/main.py:<module>"]);
    // back again, then the caller's file removed
    write_file(
        &root,
        "bill/app/main.py",
        CHAIN.iter().find(|f| f.0 == "bill/app/main.py").unwrap().1,
    );
    assert_eq!(skim(&root, &["index"]).code, 0);
    assert!(callers(&root).contains(&"bill/app/main.py:post_entry".to_string()));
    std::fs::remove_file(root.join("bill/app/main.py")).unwrap();
    assert_eq!(skim(&root, &["index"]).code, 0);
    assert_eq!(callers(&root), ["ledger/app/main.py:<module>"]);
}
