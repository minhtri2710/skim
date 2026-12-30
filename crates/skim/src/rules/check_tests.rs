//! The rules end to end (test/rules.test.ts): findings of the fixture project, the benchmark idempotency corpus, the
//! idempotency guards and the rules config.

use std::path::{Path, PathBuf};

use super::check::run_checks;
use super::sarif::{SarifFinding, to_sarif};
use crate::slice::graph::CallGraph;
use crate::store::Store;
use crate::tmpdir::TmpDir;
use skim_core::js::{self, Value};
use skim_core::model::FindingFact;

fn copy_dir(from: &Path, to: &Path, skip: &[&str]) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let name = e.file_name().to_string_lossy().to_string();
        if skip.contains(&name.as_str()) {
            continue;
        }
        let (src, dst) = (e.path(), to.join(&name));
        if e.file_type().unwrap().is_dir() {
            copy_dir(&src, &dst, skip);
        } else {
            std::fs::copy(&src, &dst).unwrap();
        }
    }
}

fn tmp(name: &str) -> TmpDir {
    TmpDir::canonical(&format!("rules-{name}"))
}

fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/app")
}

fn copy_fixture(name: &str) -> TmpDir {
    let root = tmp(name);
    copy_dir(&fixture_path(), &root, &[".skim"]);
    root
}

fn edit(root: &Path, file: &str, from: &str, to: &str) {
    let p = root.join(file);
    let text = std::fs::read_to_string(&p).unwrap();
    assert!(text.contains(from), "{from} not in {file}");
    std::fs::write(p, text.replacen(from, to, 1)).unwrap();
}

fn index(root: &Path) -> (crate::workspace::Workspace, Store) {
    let ws = crate::workspace::load_workspace(root.to_str().unwrap()).unwrap();
    let store = crate::store::open_database(":memory:").unwrap();
    crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native).unwrap();
    (ws, store)
}

fn run(ws: &crate::workspace::Workspace, store: &Store) -> Vec<FindingFact> {
    let graph = CallGraph::new(store);
    run_checks(ws, store, &ws.root, &graph, None).unwrap()
}

fn check(root: &Path) -> Vec<FindingFact> {
    let (ws, store) = index(root);
    run(&ws, &store)
}

fn summary(fs: &[FindingFact]) -> Vec<String> {
    let mut v: Vec<String> = fs
        .iter()
        .map(|f| {
            format!(
                "{} {}:{}",
                f.rule_id, f.location.file, f.location.start_line
            )
        })
        .collect();
    js::sort_strings(&mut v);
    v
}

fn field<'a>(v: &'a Value, k: &str) -> &'a Value {
    v.as_object().and_then(|o| o.get(k)).unwrap_or(&Value::Null)
}

fn webhook(fs: &[FindingFact]) -> Vec<&FindingFact> {
    fs.iter()
        .filter(|f| f.rule_id == "idempotency" && f.location.file == "src/routes/webhooks.ts")
        .collect()
}

fn rejected(f: &FindingFact) -> Vec<(String, String)> {
    field(&f.evidence, "rejected")
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                field(r, "at").as_str().unwrap().to_string(),
                field(r, "reason").as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn rules_on_the_fixture() {
    let root = fixture_path();
    let (ws, store) = index(&root);
    let findings = run(&ws, &store);

    assert_eq!(
        summary(&findings),
        [
            "forbidden:ui-not-to-db src/ui/view.ts:1",
            "idempotency src/consumers/payment.ts:10",
            "idempotency src/routes/webhooks.ts:16",
            "no-circular src/util/format.ts:1"
        ]
    );
    assert!(
        !findings
            .iter()
            .any(|f| f.rule_id == "idempotency" && f.evidence.to_json().contains("handleRefund"))
    );
    let cycle = findings
        .iter()
        .find(|f| f.rule_id == "no-circular")
        .unwrap();
    let members: Vec<&str> = field(&cycle.evidence, "members")
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap())
        .collect();
    assert_eq!(members, ["src/util/format.ts", "src/util/money.ts"]);

    // the idempotency evidence carries the path, the write and its statement slice
    let f = findings
        .iter()
        .find(|x| x.location.file == "src/routes/webhooks.ts")
        .unwrap();
    assert_eq!(
        field(field(&f.evidence, "entryPoint"), "detail").as_str(),
        Some("POST /webhooks/stripe")
    );
    assert_eq!(
        field(field(&f.evidence, "effect"), "operation").as_str(),
        Some("insert")
    );
    let reasons: Vec<&str> = field(
        &field(&f.evidence, "slices").as_array().unwrap()[0],
        "lines",
    )
    .as_array()
    .unwrap()
    .iter()
    .map(|l| field(l, "reason").as_str().unwrap())
    .collect();
    assert_eq!(reasons, ["param", "data", "data", "control", "sink"]);
    assert_eq!(f.severity, "error");

    // findings are stored and identical across runs
    let ids = |fs: &[FindingFact]| fs.iter().map(|f| f.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&store.list_findings().unwrap()), ids(&findings));
    assert_eq!(ids(&run(&ws, &store)), ids(&findings));
    assert_eq!(ids(&check(&root)), ids(&findings));

    // SARIF 2.1.0 output has one result per finding
    let sarif = to_sarif(
        &findings.iter().map(SarifFinding::plain).collect::<Vec<_>>(),
        "0.0.0",
    )
    .unwrap();
    assert_eq!(field(&sarif, "version").as_str(), Some("2.1.0"));
    let run0 = &field(&sarif, "runs").as_array().unwrap()[0];
    let results = field(run0, "results").as_array().unwrap();
    assert_eq!(results.len(), findings.len());
    let rules = field(field(field(run0, "tool"), "driver"), "rules")
        .as_array()
        .unwrap();
    for r in results {
        let i = field(r, "ruleIndex").as_f64().unwrap() as usize;
        assert_eq!(field(&rules[i], "id").as_str(), field(r, "ruleId").as_str());
    }
    let mut levels: Vec<&str> = results
        .iter()
        .map(|r| field(r, "level").as_str().unwrap())
        .collect();
    levels.sort();
    assert_eq!(levels, ["error", "error", "error", "warning"]);
}

#[test]
fn idempotency_corpus_without_installed_packages() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench/corpus");
    let root = tmp("corpus");
    copy_dir(
        &corpus.join("idempotency/ts"),
        &root,
        &[".skim", "node_modules"],
    );
    assert!(!root.join("node_modules").exists());
    let expected =
        js::parse_json(&std::fs::read_to_string(corpus.join("expected.json")).unwrap()).unwrap();
    let labeled: Vec<&Value> = field(&expected, "findings")
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| field(f, "category").as_str() == Some("idempotency"))
        .collect();
    let mut want: Vec<String> = labeled
        .iter()
        .filter(|f| field(f, "shouldFlag") == &Value::Bool(true))
        .map(|f| {
            format!(
                "idempotency {}:{}",
                &field(f, "file").as_str().unwrap()["idempotency/ts/".len()..],
                field(f, "line").as_f64().unwrap() as i64
            )
        })
        .collect();
    js::sort_strings(&mut want);
    assert!(labeled.len() > want.len());
    let found: Vec<FindingFact> = check(&root)
        .into_iter()
        .filter(|f| f.rule_id == "idempotency")
        .collect();
    assert_eq!(summary(&found), want);
}

#[test]
fn idempotency_guards() {
    // a db read feeding an early return before the write is a guard
    let root = copy_fixture("guard-read");
    edit(
        &root,
        "src/routes/webhooks.ts",
        "  if (event.type ===",
        "  const seen = await prisma.payment.findUnique({ where: { eventId: event.id } });\n  if (seen) return res.status(200).send();\n  if (event.type ===",
    );
    assert!(webhook(&check(&root)).is_empty());

    // a read whose result does not decide anything is not a guard
    let root = copy_fixture("guard-undecided");
    edit(
        &root,
        "src/routes/webhooks.ts",
        "  if (event.type ===",
        "  await prisma.payment.findUnique({ where: { eventId: event.id } });\n  if (event.type ===",
    );
    assert_eq!(webhook(&check(&root)).len(), 1);

    // a dedupe check through a wrapper function counts as a db read
    let root = copy_fixture("guard-wrapper");
    edit(
        &root,
        "src/routes/webhooks.ts",
        "import { prisma } from \"../db\";",
        "import { findOrder, prisma } from \"../db\";",
    );
    edit(
        &root,
        "src/routes/webhooks.ts",
        "  if (event.type ===",
        "  if (await findOrder(event.id)) throw new Error(\"duplicate\");\n  if (event.type ===",
    );
    assert!(webhook(&check(&root)).is_empty());

    // an upsert earlier on the path whose result decides nothing is not a guard, and is named as rejected
    let root = copy_fixture("guard-upsert");
    edit(
        &root,
        "src/routes/webhooks.ts",
        "  if (event.type ===",
        "  await prisma.refund.upsert({ where: { eventId: event.id }, create: { id: event.id, eventId: event.id, amountCents: 0 }, update: {} });\n  if (event.type ===",
    );
    let all = check(&root);
    let fs = webhook(&all);
    assert_eq!(
        rejected(fs[0]),
        [(
            "src/routes/webhooks.ts:15".to_string(),
            "the upsert of refund before it decides nothing about this write".to_string()
        )]
    );

    // a read check on another value than the write's is not a guard
    let root = copy_fixture("guard-other");
    edit(
        &root,
        "src/routes/webhooks.ts",
        "  if (event.type ===",
        "  const other = await prisma.payment.findUnique({ where: { id: \"fixed\" } });\n  if (other) return res.status(200).send();\n  if (event.type ===",
    );
    let all = check(&root);
    let reasons: Vec<String> = rejected(webhook(&all)[0])
        .into_iter()
        .map(|r| r.1)
        .collect();
    assert_eq!(
        reasons,
        ["if (other) tests a read keyed by no value of the delivery"]
    );

    // Python: a dict-keyed dedupe read guards the write it keys, a read of another key does not
    let root = tmp("guard-py");
    std::fs::create_dir_all(root.join("app")).unwrap();
    std::fs::write(root.join("pyproject.toml"), "[project]\nname = \"x\"\n").unwrap();
    let handler = |route: &str, name: &str, key: &str| {
        format!(
            "@app.post(\"{route}\")\ndef {name}(evt: dict):\n    seen = conn.execute(\"SELECT 1 FROM t WHERE id = ?\", (evt[\"{key}\"],)).fetchone()\n    if seen:\n        return {{}}\n    conn.execute(\"INSERT INTO t (id) VALUES (?)\", (evt[\"id\"],))\n    return {{}}\n"
        )
    };
    std::fs::write(
        root.join("app/main.py"),
        format!("import sqlite3\nfrom fastapi import FastAPI\n\napp = FastAPI()\nconn = sqlite3.connect(\"x.db\")\n\n\n{}\n\n{}", handler("/webhooks/a", "same_key", "id"), handler("/webhooks/b", "other_key", "user")),
    )
    .unwrap();
    let found: Vec<FindingFact> = check(&root)
        .into_iter()
        .filter(|f| f.rule_id == "idempotency")
        .collect();
    assert_eq!(summary(&found), ["idempotency app/main.py:22"]);
    let reasons: Vec<String> = rejected(&found[0]).into_iter().map(|r| r.1).collect();
    assert_eq!(
        reasons,
        ["if seen: tests a read keyed by evt[\"user\"], which the write does not use"]
    );

    // an idempotency key header on the path is a guard
    let root = copy_fixture("guard-key");
    edit(
        &root,
        "src/routes/webhooks.ts",
        "  const payment = { id: event.data.id,",
        "  const payment = { id: req.headers[\"idempotency-key\"] ?? event.data.id,",
    );
    assert!(webhook(&check(&root)).is_empty());

    // extraGuards patterns match path lines
    let root = copy_fixture("guard-extra");
    edit(
        &root,
        "src/routes/webhooks.ts",
        "  if (event.type ===",
        "  if (event.type === \"x\" || withLock(event.id)) return res.send();\n  if (event.type ===",
    );
    edit(
        &root,
        "src/routes/webhooks.ts",
        "export const webhooksRouter",
        "declare function withLock(id: string): boolean;\nexport const webhooksRouter",
    );
    assert_eq!(webhook(&check(&root)).len(), 1);
    edit(
        &root,
        ".skim-rules.yaml",
        "extraGuards: []",
        "extraGuards: ['withLock\\(']",
    );
    assert!(webhook(&check(&root)).is_empty());

    // non-idempotent writes reached through wrappers are found, with the full call path
    let root = copy_fixture("guard-wrapped-write");
    edit(
        &root,
        "src/routes/webhooks.ts",
        "import { prisma } from \"../db\";",
        "import { prisma, saveOrder } from \"../db\";",
    );
    edit(
        &root,
        "src/routes/webhooks.ts",
        "  const event = req.body as StripeEvent;\n  const refund",
        "  const event = req.body as StripeEvent;\n  await saveOrder({ id: event.id, customerId: \"c\", totalCents: 0 });\n  const refund",
    );
    let all = check(&root);
    let f = all.iter().find(|x| x.location.file == "src/db.ts").unwrap();
    assert_eq!(f.rule_id, "idempotency");
    let path: Vec<(String, String)> = field(&f.evidence, "path")
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                field(p, "target").as_str().unwrap().to_string(),
                field(p, "at").as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        path,
        [
            (
                "src/routes/webhooks.ts:handleRefund".to_string(),
                "src/routes/webhooks.ts:23".to_string()
            ),
            ("src/db.ts:saveOrder".to_string(), "src/db.ts:8".to_string())
        ]
    );
}

/// One helper reached by routes passing it different actuals: the guard inside it counts for the route whose argument
/// derives from the delivery, not for the ones that pass a value made on the spot or cannot be matched.
#[test]
fn a_guard_in_a_helper_counts_only_for_the_delivery_passed_to_it() {
    let helper = "declare function randomUUID(): string;
async function processEvent(eventId: string, amount: number) {
  const seen = await prisma.payment.findUnique({ where: { eventId } });
  if (seen) return;
  await prisma.payment.create({ data: { id: eventId, eventId, amountCents: amount } });
}
webhooksRouter.post(\"/webhooks/stable\", async (req: Request, res: Response) => {
  const event = req.body as StripeEvent;
  const key = event.id;
  await processEvent(key, event.data.amount);
  return res.status(200).send();
});
webhooksRouter.post(\"/webhooks/fresh\", async (req: Request, res: Response) => {
  const event = req.body as StripeEvent;
  const key = randomUUID();
  await processEvent(key, event.data.amount);
  return res.status(200).send();
});
webhooksRouter.post(\"/webhooks/shadowed\", async (req: Request, res: Response) => {
  const event = req.body as StripeEvent;
  {
    const event = { id: randomUUID(), data: { amount: 1 } };
    await processEvent(event.id, event.data.amount);
  }
  return res.status(200).send();
});
webhooksRouter.post(\"/webhooks/spread\", async (req: Request, res: Response) => {
  const event = req.body as StripeEvent;
  await processEvent(...([event.id, event.data.amount] as [string, number]));
  return res.status(200).send();
});
";
    let root = copy_fixture("helper-actuals");
    let p = root.join("src/routes/webhooks.ts");
    let text = std::fs::read_to_string(&p).unwrap();
    std::fs::write(&p, format!("{text}{helper}")).unwrap();
    let all = check(&root);
    let route = |f: &&FindingFact| {
        field(field(&f.evidence, "entryPoint"), "detail")
            .as_str()
            .unwrap()
            .to_string()
    };
    // the write inside the helper, not the fixture's own handlers the routes also reach
    let write_line = std::fs::read_to_string(&p)
        .unwrap()
        .lines()
        .position(|l| l.contains("data: { id: eventId"))
        .unwrap()
        + 1;
    let by_route = |name: &str| {
        webhook(&all)
            .into_iter()
            .find(|f| route(f).ends_with(name) && f.location.start_line as usize == write_line)
    };
    assert!(by_route("/webhooks/stable").is_none());
    let fresh = by_route("/webhooks/fresh").expect("fresh");
    assert!(
        rejected(fresh)
            .iter()
            .any(|r| r.1.contains("keyed by no value of the delivery")),
        "{:?}",
        rejected(fresh)
    );
    assert!(by_route("/webhooks/shadowed").is_some());
    // a call that cannot be matched to the parameters is named as uncertain, not trusted
    let spread = by_route("/webhooks/spread").expect("spread");
    let uncertainty = field(&spread.evidence, "uncertainty").to_json();
    assert!(
        uncertainty.contains("does not match its arguments"),
        "{uncertainty}"
    );
}

#[test]
fn rules_config() {
    // the layer rule flags a lower layer importing a higher one
    let root = copy_fixture("cfg-layers");
    edit(
        &root,
        "src/domain/pricing.ts",
        "import { toCents } from \"../util/money\";",
        "import { toCents } from \"../util/money\";\nimport { saveOrder } from \"../db\";\nexport const persist = saveOrder;",
    );
    let layers: Vec<FindingFact> = check(&root)
        .into_iter()
        .filter(|f| f.rule_id == "layers")
        .collect();
    assert_eq!(summary(&layers), ["layers src/domain/pricing.ts:2"]);
    assert!(layers[0].message.contains("higher layer infra"));

    // a cycle closed only by a type-only import is reported
    let root = copy_fixture("cfg-cycle");
    edit(
        &root,
        "src/util/format.ts",
        "import { CURRENCY } from \"./money\";",
        "import type { Money } from \"./money\";\nexport type Amount = Money;\nconst CURRENCY = \"EUR\";",
    );
    edit(
        &root,
        "src/util/money.ts",
        "export const CURRENCY = \"EUR\";",
        "export const CURRENCY = \"EUR\";\nexport type Money = number;",
    );
    let cycles: Vec<FindingFact> = check(&root)
        .into_iter()
        .filter(|f| f.rule_id == "no-circular")
        .collect();
    assert_eq!(summary(&cycles), ["no-circular src/util/format.ts:1"]);

    // invalid config fails with the offending path
    let root = copy_fixture("cfg-invalid");
    std::fs::write(
        root.join(".skim-rules.yaml"),
        "forbidden:\n  - name: x\n    from: { path: '(' }\n    to: { path: a, package: b }\n",
    )
    .unwrap();
    let err = crate::config::load_rules_config(&root).unwrap_err();
    assert!(
        err.contains("forbidden.0.from.path: invalid regular expression"),
        "{err}"
    );

    // without a config file, cycles, idempotency and the unused rules are still checked
    let root = copy_fixture("cfg-none");
    std::fs::remove_file(root.join(".skim-rules.yaml")).unwrap();
    assert_eq!(
        summary(&check(&root)),
        [
            "idempotency src/consumers/payment.ts:10",
            "idempotency src/routes/webhooks.ts:16",
            "no-circular src/util/format.ts:1",
            "unused:export src/clients/notify.ts:1",
            "unused:export src/clients/notify.ts:5",
            "unused:export src/domain/pricing.ts:11",
            "unused:file src/ui/view.ts:1",
        ]
    );
}

const KEY_SCHEMA: &str = "CREATE TABLE grants (id TEXT PRIMARY KEY, amount INT);\nCREATE TABLE fees (event_id TEXT, kind TEXT, amount INT, UNIQUE (event_id, kind));\n";

fn key_project(name: &str, app: &str) -> TmpDir {
    let root = tmp(name);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("db")).unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{"name":"keys","private":true}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"target":"ES2022","module":"ESNext","moduleResolution":"Bundler","strict":true,"noEmit":true},"include":["src"]}"#,
    )
    .unwrap();
    std::fs::write(root.join("db/schema.sql"), KEY_SCHEMA).unwrap();
    std::fs::write(
        root.join("src/app.ts"),
        format!(
            "import express from \"express\";\nimport {{ randomUUID }} from \"node:crypto\";\nimport {{ Pool }} from \"pg\";\nconst pool = new Pool();\nconst app = express();\n{app}"
        ),
    )
    .unwrap();
    root
}

fn key_findings(name: &str, app: &str) -> Vec<FindingFact> {
    check(&key_project(name, app))
        .into_iter()
        .filter(|f| f.rule_id == "idempotency")
        .collect()
}

fn handler(body: &str) -> String {
    format!(
        "app.post(\"/webhooks/x\", async (req, res) => {{\n  const evt = req.body as {{ id: string; kind: string; amount: number }};\n{body}  res.sendStatus(200);\n}});\n"
    )
}

#[test]
fn unique_key_needs_every_component_stable_across_retries() {
    // the primary key is bound from the delivery: a redelivery fails on it
    let stable = handler(
        "  await pool.query(\"INSERT INTO grants (id, amount) VALUES ($1, $2)\", [evt.id, evt.amount]);\n",
    );
    assert!(key_findings("key-pk", &stable).is_empty());

    // placeholders numbered out of column order still pair each column with its own value
    let swapped = handler(
        "  await pool.query(\"INSERT INTO grants (amount, id) VALUES ($2, $1)\", [evt.id, evt.amount]);\n",
    );
    assert!(key_findings("key-swapped", &swapped).is_empty());
    let swapped_fresh = handler(
        "  await pool.query(\"INSERT INTO grants (amount, id) VALUES ($2, $1)\", [randomUUID(), evt.amount]);\n",
    );
    assert_eq!(key_findings("key-swapped-fresh", &swapped_fresh).len(), 1);

    // a fresh UUID as the key, with an unrelated value of the delivery elsewhere in the row, is no guard
    let fresh = handler(
        "  const id = randomUUID();\n  await pool.query(\"INSERT INTO grants (id, amount) VALUES ($1, $2)\", [id, evt.amount]);\n",
    );
    let found = key_findings("key-fresh", &fresh);
    assert_eq!(found.len(), 1);
    let evidence = found[0].evidence.to_json();
    assert!(
        evidence.contains("column id takes id, which is made per attempt"),
        "{evidence}"
    );

    // the same through the key moving to the amount slot
    let moved = handler(
        "  await pool.query(\"INSERT INTO grants (amount, id) VALUES ($1, $2)\", [evt.id, randomUUID()]);\n",
    );
    assert_eq!(key_findings("key-moved", &moved).len(), 1);

    // a composite key whose parts both come from the delivery guards; one unstable part does not
    let composite = handler(
        "  await pool.query(\"INSERT INTO fees (event_id, kind, amount) VALUES ($1, $2, $3)\", [evt.id, evt.kind, evt.amount]);\n",
    );
    let c = key_findings("key-composite", &composite);
    assert!(c.is_empty(), "{}", c[0].evidence.to_json());
    let half = handler(
        "  await pool.query(\"INSERT INTO fees (event_id, kind, amount) VALUES ($1, $2, $3)\", [evt.id, Date.now().toString(), evt.amount]);\n",
    );
    assert_eq!(key_findings("key-half", &half).len(), 1);
    let constant = handler(
        "  await pool.query(\"INSERT INTO fees (event_id, kind, amount) VALUES ($1, $2, $3)\", [evt.id, \"fee\", evt.amount]);\n",
    );
    assert_eq!(key_findings("key-const", &constant).len(), 1);

    // parameters held in a variable cannot be tied to columns: not a guard, with the reason said
    let opaque = handler(
        "  const params = [evt.id, evt.amount];\n  await pool.query(\"INSERT INTO grants (id, amount) VALUES ($1, $2)\", params);\n",
    );
    let found = key_findings("key-opaque", &opaque);
    assert_eq!(found.len(), 1);
    assert!(
        found[0]
            .evidence
            .to_json()
            .contains("not listed in the call")
    );
}
