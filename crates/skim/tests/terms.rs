//! Domain terms and names without diacritics: a declared phrase names its targets only when no symbol has it as its
//! name; a name typed without its diacritics names the one symbol that has it, never one of several. Terms are data:
//! nothing runs or connects; terms validates every target against the index. CLI and MCP answer alike.

mod support;

use std::net::TcpListener;
use std::path::Path;

use serde_json::{Value, json};
use skim::tmpdir::TmpDir;
use support::{Mcp, skim, write_file};

const RULES: &str = "terms:
  - {phrase: Lãi suất, targets: ['py/interest.py:calcular_interés'], note: interest in Vietnamese}
  - {phrase: refund flow, targets: ['ts/refund.ts:refund', 'py/refund.py:reembolsar']}
  - {phrase: aplicar, targets: ['ts/refund.ts:refund']}
";

fn repo(label: &str, rules: Option<&str>) -> TmpDir {
    let root = TmpDir::canonical(label);
    write_file(
        &root,
        "py/interest.py",
        "TASA = 0.02\n\n\ndef calcular_interés(saldo, meses):\n    return saldo * TASA * meses / 12\n\n\ndef aplicar(cuenta):\n    if cuenta is None:\n        raise ValueError('cuenta')\n    return calcular_interés(cuenta, 1)\n",
    );
    write_file(
        &root,
        "py/vn.py",
        "def tính_tổng(a, b):\n    return a + b\n\n\ndef đơn_hàng(x):\n    return tính_tổng(x, 1)\n",
    );
    write_file(&root, "py/a.py", "def cálculo():\n    return 1\n");
    write_file(&root, "py/b.py", "def calculó():\n    return 2\n");
    write_file(
        &root,
        "py/refund.py",
        "def reembolsar(pedido):\n    return pedido\n",
    );
    write_file(
        &root,
        "ts/refund.ts",
        "export function refund(id: string): string {\n  return id;\n}\nexport function dup(): number {\n  return 1;\n}\n",
    );
    write_file(
        &root,
        "ts/other.ts",
        "export function dup(): number {\n  return 2;\n}\n",
    );
    if let Some(r) = rules {
        write_file(&root, ".skim-rules.yaml", r);
    }
    let indexed = skim(&root, &["index"]);
    assert_eq!(indexed.code, 0, "{}{}", indexed.stdout, indexed.stderr);
    root
}

fn json_of(root: &Path, args: &[&str]) -> Value {
    let mut all = args.to_vec();
    all.push("--json");
    let r = skim(root, &all);
    assert_eq!(r.code, 0, "{args:?}: {}{}", r.stdout, r.stderr);
    serde_json::from_str(&r.stdout).unwrap()
}

fn err_of(root: &Path, args: &[&str]) -> String {
    let r = skim(root, args);
    assert_eq!(r.code, 2, "{args:?}: {}", r.stdout);
    r.stderr
}

#[test]
fn names_without_diacritics_resolve_only_when_one_symbol_has_them() {
    let root = repo("terms-fold", None);
    for (typed, canonical) in [
        ("calcular_interes", "py/interest.py:calcular_interés"),
        (
            "py/interest.py:calcular_interes",
            "py/interest.py:calcular_interés",
        ),
        ("tinh_tong", "py/vn.py:tính_tổng"),
        ("don_hang", "py/vn.py:đơn_hàng"),
    ] {
        let v = json_of(&root, &["context", typed]);
        assert_eq!(v["title"], format!("context of {canonical}"), "{typed}");
        assert_eq!(v["data"]["resolvedBy"]["via"], "folded-name", "{typed}");
        assert!(
            v["caveats"][0]
                .as_str()
                .unwrap()
                .contains("without its diacritics"),
            "{typed}: {}",
            v["caveats"]
        );
        assert!(
            v["confidence"]["sources"]
                .as_array()
                .unwrap()
                .contains(&json!("folded-name")),
            "{typed}"
        );
    }
    // the exact name needs no folding and says nothing about it
    let exact = json_of(&root, &["context", "calcular_interés"]);
    assert!(exact["data"].get("resolvedBy").is_none());
    // the folded answer cites the same verified source lines and claims as the canonical target
    let folded = json_of(&root, &["context", "calcular_interes"]);
    assert_eq!(folded["citations"], exact["citations"]);
    assert_eq!(folded["claims"], exact["claims"]);
    assert!(
        exact["citations"].as_array().is_some_and(|c| !c.is_empty()),
        "{}",
        exact["citations"]
    );
    // case stays significant, as in exact names: nothing is guessed
    assert!(err_of(&root, &["context", "Don_Hang"]).contains("invalid target \"Don_Hang\""));
    // two symbols fold to one name: none is guessed, both are listed
    let e = err_of(&root, &["context", "calculo"]);
    assert!(
        e.contains("\"calculo\" without diacritics names 2 symbols, none is chosen")
            && e.contains("py/a.py:cálculo")
            && e.contains("py/b.py:calculó"),
        "{e}"
    );
    // explore follows the same rule; a fold of several is a search, not a choice
    let v = json_of(&root, &["explore", "calcular_interes"]);
    assert_eq!(v["data"]["kind"], "symbol");
    assert_eq!(v["data"]["resolvedBy"]["via"], "folded-name");
    assert_eq!(
        json_of(&root, &["explore", "calculo"])["data"]["kind"],
        "search"
    );
}

#[test]
fn declared_terms_name_their_targets_and_never_shadow_a_symbol() {
    let root = repo("terms-declared", Some(RULES));
    // one target: the term is that target, with its provenance
    for typed in ["lai suat", "Lãi suất", "LAI-SUAT"] {
        let v = json_of(&root, &["context", typed]);
        assert_eq!(
            v["title"], "context of py/interest.py:calcular_interés",
            "{typed}"
        );
        assert_eq!(v["data"]["resolvedBy"]["via"], "declared-term");
        assert_eq!(v["data"]["resolvedBy"]["phrase"], "Lãi suất");
        assert!(
            v["confidence"]["sources"]
                .as_array()
                .unwrap()
                .contains(&json!("declared-term"))
        );
        let direct = json_of(&root, &["context", "py/interest.py:calcular_interés"]);
        assert_eq!(v["citations"], direct["citations"], "{typed}");
        assert_eq!(v["claims"], direct["claims"], "{typed}");
    }
    // an exact symbol name always wins over a term with that phrase
    let v = json_of(&root, &["context", "aplicar"]);
    assert_eq!(v["title"], "context of py/interest.py:aplicar");
    assert!(v["data"].get("resolvedBy").is_none());
    // several targets: no single target command takes it; explore lists each as a match, none chosen
    let e = err_of(&root, &["context", "refund flow"]);
    assert!(
        e.contains("the term \"refund flow\" (.skim-rules.yaml) names 2 symbols, none is chosen")
            && e.contains("ts/refund.ts:refund")
            && e.contains("py/refund.py:reembolsar"),
        "{e}"
    );
    let v = json_of(&root, &["explore", "refund flow"]);
    assert_eq!(v["data"]["kind"], "term");
    assert_eq!(
        v["data"]["parts"]["term"]["targets"],
        json!(["ts/refund.ts:refund", "py/refund.py:reembolsar"])
    );
    let parts: Vec<&String> = v["data"]["parts"].as_object().unwrap().keys().collect();
    assert!(
        parts.contains(&&"match ts/refund.ts:refund".to_string())
            && parts.contains(&&"match py/refund.py:reembolsar".to_string()),
        "{parts:?}"
    );
    // discover lists the declared targets apart from what it found, with their provenance
    let r = skim(&root, &["discover", "refund flow"]);
    assert_eq!(r.code, 0);
    assert!(
        r.stdout.contains("## Declared term refund flow (2)\nts/refund.ts:refund  [function] lines 1-3  (declared-term)\npy/refund.py:reembolsar  [function] lines 1-2  (declared-term)"),
        "{}",
        r.stdout
    );
    let d = json_of(&root, &["discover", "refund flow"]);
    assert_eq!(d["data"]["term"]["source"], "declared-term");
    assert_eq!(
        d["data"]["term"]["targets"][1],
        json!({"declared": "py/refund.py:reembolsar", "target": "py/refund.py:reembolsar"})
    );
    // MCP answers the same
    let mut mcp = Mcp::start(&root);
    mcp.initialize();
    let data = |mcp: &mut Mcp, tool: &str, args: Value| {
        let a = mcp.call(tool, args.clone());
        assert!(!Mcp::is_error(&a), "{tool} {args}: {}", Mcp::text(&a));
        a["result"]["structuredContent"]["data"].clone()
    };
    let cli = json_of(&root, &["context", "lai suat"]);
    assert_eq!(
        data(&mut mcp, "skim_context", json!({"target": "lai suat"})),
        cli["data"]
    );
    assert_eq!(
        data(
            &mut mcp,
            "skim_context",
            json!({"target": "calcular_interes"})
        )["resolvedBy"]["via"],
        "folded-name"
    );
    assert_eq!(
        data(&mut mcp, "skim_explore", json!({"query": "refund flow"}))["kind"],
        "term"
    );
    assert_eq!(
        data(&mut mcp, "skim_discover", json!({"query": "refund flow"}))["term"],
        d["data"]["term"]
    );
    mcp.finish();
}

#[test]
fn unmapped_queries_answer_as_without_terms() {
    let with = repo("terms-with", Some(RULES));
    let without = repo("terms-without", None);
    // queries whose text is not in .skim-rules.yaml (a workspace file discover reads like any other)
    for args in [
        &["discover", "dup"][..],
        &["discover", "lai"],
        &["explore", "lai"],
        &["discover", "saldo"],
        &["discover", "tính"],
        &["explore", "dup"],
        &["explore", "pedido saldo"],
        &["context", "ts/refund.ts:refund"],
        &["query", "symbol", "calc"],
    ] {
        let a = skim(&with, args);
        let b = skim(&without, args);
        assert_eq!((a.code, &a.stdout), (b.code, &b.stdout), "{args:?}");
    }
}

#[test]
fn terms_reports_missing_stale_ambiguous_and_shadowed_terms_without_running_anything() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let rules = format!(
        "terms:
  - {{phrase: interest, targets: ['py/interest.py:calcular_interés']}}
  - {{phrase: pay out, targets: ['ts/refund.ts:refund', 'py/refund.py:reembolsar', 'ts/refund.ts:refund']}}
  - {{phrase: ghost, targets: ['ts/nope.ts:x']}}
  - {{phrase: twin, targets: [dup]}}
  - {{phrase: aplicar, targets: ['ts/refund.ts:refund']}}
  - {{phrase: remote, targets: ['http://127.0.0.1:{port}/x', '$(touch pwned)']}}
"
    );
    let root = repo("terms-check", Some(&rules));
    let r = skim(&root, &["terms", "--json"]);
    assert_eq!(r.code, 1, "{}{}", r.stdout, r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    let status: Vec<&str> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["status"].as_str().unwrap())
        .collect();
    assert_eq!(
        status,
        [
            "ok",
            "duplicate",
            "missing",
            "ambiguous",
            "shadowed",
            "missing"
        ]
    );
    assert_eq!(v["data"][4]["shadowedBy"], "py/interest.py:aplicar");
    assert!(
        v["data"][3]["targets"][0]["error"]
            .as_str()
            .unwrap()
            .starts_with("ambiguous: \"dup\" names 2 symbols"),
        "{}",
        v["data"][3]
    );
    // a renamed target is stale, with the candidates of its file
    write_file(
        &root,
        "py/interest.py",
        "TASA = 0.02\n\n\ndef calcular_interes_simple(saldo, meses):\n    return saldo * TASA * meses / 12\n",
    );
    let v: Value = serde_json::from_str(&skim(&root, &["terms", "--json"]).stdout).unwrap();
    assert_eq!(v["data"][0]["status"], "stale");
    assert!(
        v["data"][0]["targets"][0]["error"]
            .as_str()
            .unwrap()
            .contains("candidates: py/interest.py:calcular_interes_simple"),
        "{}",
        v["data"][0]
    );
    // a query naming a broken term says so instead of guessing
    let e = err_of(&root, &["context", "interest"]);
    assert!(
        e.contains("is the term \"interest\" (.skim-rules.yaml), whose target \"py/interest.py:calcular_interés\" names no single symbol"),
        "{e}"
    );
    // terms are data: nothing connected, nothing ran
    assert!(listener.accept().is_err(), "a term target was fetched");
    assert!(!root.join("pwned").exists());
    // without terms: nothing to check, exit 0; a set with a shadowed term exits 1
    let empty = repo("terms-none", None);
    let r = skim(&empty, &["terms"]);
    assert_eq!(r.code, 0);
    assert!(r.stdout.contains("no terms declared"), "{}", r.stdout);
    let ok = repo("terms-ok", Some(RULES));
    let r = skim(&ok, &["terms"]);
    assert_eq!(r.code, 1, "aplicar is shadowed: {}", r.stdout);
    assert!(r.stdout.contains("status: shadowed"), "{}", r.stdout);
}
