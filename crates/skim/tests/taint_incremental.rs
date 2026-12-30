//! Taint findings across edits: a cached file is analyzed again only when something its analysis read changed, and
//! the findings after any edit equal a fresh run's, evidence included.

use std::path::Path;

use skim::index::frontend::Native;
use skim::index::index_workspace;
use skim::rules::taint::taint_findings;
use skim::slice::source::SourceView;
use skim::store::{Store, open_database};
use skim::tmpdir::TmpDir;
use skim::workspace::load_workspace;

const FILES: &[(&str, &str)] = &[
    (
        "package.json",
        "{\"name\":\"t\",\"private\":true,\"dependencies\":{\"express\":\"4\"}}\n",
    ),
    (
        "tsconfig.json",
        "{\"compilerOptions\":{\"strict\":true,\"module\":\"esnext\",\"moduleResolution\":\"bundler\",\"target\":\"es2022\",\"types\":[],\"esModuleInterop\":true},\"include\":[\"src\"]}\n",
    ),
    (
        "src/a.ts",
        "import express from 'express';\nimport { forward } from './b';\nconst app = express();\napp.post('/a', (req, res) => {\n  forward(req.body.cmd);\n  res.send('ok');\n});\n",
    ),
    (
        "src/b.ts",
        "import { run } from './c';\nexport function forward(x: string) {\n  run(x);\n}\n",
    ),
    (
        "src/c.ts",
        "import { exec } from 'child_process';\nexport function run(cmd: string) {\n  exec(cmd);\n}\n",
    ),
    (
        "src/d.ts",
        "import express from 'express';\nconst app = express();\napp.get('/d', (req, res) => {\n  res.send(String(req.query.q));\n});\n",
    ),
    (
        "py/app.py",
        "from flask import request\nfrom .repo import find\n\ndef view(cursor):\n    find(cursor, request.args.get('n'))\n",
    ),
    ("py/__init__.py", ""),
    (
        "py/repo.py",
        "def find(cursor, name):\n    cursor.execute('SELECT ' + name)\n",
    ),
    ("py/other.py", "def other(x):\n    return x\n"),
];

fn project(label: &str) -> TmpDir {
    let root = TmpDir::new(label);
    for (path, text) in FILES {
        write(&root, path, text);
    }
    root
}

fn write(root: &Path, path: &str, text: &str) {
    let p = root.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn replace(root: &Path, path: &str, from: &str, to: &str) {
    let text = std::fs::read_to_string(root.join(path)).unwrap();
    assert!(text.contains(from), "{from}");
    write(root, path, &text.replace(from, to));
}

/// Indexes and checks the project; returns the findings (as JSON) and the files analyzed.
fn check(root: &Path, store: &Store) -> (String, Vec<String>) {
    check_beside(root, store, None)
}

/// The same with the index of another revision beside.
fn check_beside(root: &Path, store: &Store, beside: Option<&Store>) -> (String, Vec<String>) {
    let ws = load_workspace(&root.to_string_lossy()).unwrap();
    index_workspace(&ws, store, &Native).unwrap();
    let source = SourceView::new(&ws, store);
    let out = taint_findings(&ws, store, &source, &ws.config, beside).unwrap();
    let json = out
        .findings
        .iter()
        .map(|f| f.to_js().to_json())
        .collect::<Vec<_>>()
        .join("\n");
    let mut analyzed = out.analyzed;
    analyzed.sort();
    (json, analyzed)
}

fn fresh(root: &Path) -> String {
    check(root, &open_database(":memory:").unwrap()).0
}

/// Checks, applies the edit, checks again on the same store; the second findings must equal a fresh run's.
fn after(label: &str, edit: impl Fn(&Path)) -> (String, String, Vec<String>) {
    let root = project(label);
    let store = open_database(":memory:").unwrap();
    let (before, first) = check(&root, &store);
    assert_eq!(first.len(), 8, "every file analyzed once: {first:?}");
    edit(&root);
    let (now, analyzed) = check(&root, &store);
    assert_eq!(
        now,
        fresh(&root),
        "{label}: incremental findings differ from a fresh run's"
    );
    (before, now, analyzed)
}

#[test]
fn an_unchanged_project_analyzes_nothing() {
    let (_, _, analyzed) = after("tinc-noop", |_| {});
    assert!(analyzed.is_empty(), "{analyzed:?}");
}

#[test]
fn an_edit_to_a_file_nothing_reads_leaves_every_cached_result() {
    let (_, _, analyzed) = after("tinc-unrelated", |root| {
        replace(root, "src/d.ts", "String(req.query.q)", "'ok'");
        replace(root, "py/other.py", "return x", "return x + 1");
    });
    // the two edited files are analyzed again; nothing else read either of them
    assert_eq!(analyzed, ["py/other.py", "src/d.ts"]);
}

#[test]
fn a_same_signature_edit_to_a_transitive_callee_is_analyzed_again_by_its_callers() {
    let (before, now, analyzed) = after("tinc-transitive", |root| {
        replace(
            root,
            "src/c.ts",
            "exec(cmd);",
            "exec('ls ' + cmd.replace(/;/g, ''));",
        );
    });
    assert!(
        before.contains("src/c.ts"),
        "the flow ends in c.ts: {before}"
    );
    assert!(analyzed.contains(&"src/a.ts".to_string()), "{analyzed:?}");
    assert!(analyzed.contains(&"src/c.ts".to_string()), "{analyzed:?}");
    assert_ne!(before, now);
}

#[test]
fn a_sanitizing_edit_in_a_callee_removes_the_finding_of_a_caller() {
    let (before, now, _) = after("tinc-sanitize", |root| {
        replace(
            root,
            "src/b.ts",
            "run(x);",
            "run(Number(x) as unknown as string);",
        );
    });
    assert!(before.contains("src/c.ts"));
    assert!(!now.contains("src/c.ts"), "{now}");
}

#[test]
fn a_python_callee_edit_reaches_its_caller_and_a_bystander_is_left_alone() {
    let (before, now, analyzed) = after("tinc-python", |root| {
        replace(root, "py/repo.py", "'SELECT ' + name", "'SELECT 1'");
    });
    assert!(before.contains("py/repo.py"));
    assert!(!now.contains("py/repo.py"), "{now}");
    assert!(analyzed.contains(&"py/app.py".to_string()), "{analyzed:?}");
    assert!(
        !analyzed.contains(&"py/other.py".to_string()),
        "{analyzed:?}"
    );
}

#[test]
fn removing_a_callee_file_matches_a_fresh_run() {
    let (before, now, _) = after("tinc-remove", |root| {
        std::fs::remove_file(root.join("py/repo.py")).unwrap();
    });
    assert!(before.contains("py/repo.py"));
    assert!(!now.contains("py/repo.py"));
}

/// A generated project of n files in a call chain f0 -> f1 -> ... (a cycle when closed), none of which runs a source.
fn chain(label: &str, n: usize, closed: bool) -> TmpDir {
    let root = TmpDir::new(label);
    write(&root, "package.json", "{\"name\":\"t\",\"private\":true}\n");
    write(
        &root,
        "tsconfig.json",
        "{\"compilerOptions\":{\"strict\":true,\"module\":\"esnext\",\"moduleResolution\":\"bundler\",\"target\":\"es2022\",\"types\":[]},\"include\":[\"src\"]}\n",
    );
    for i in 0..n {
        let next = if i + 1 < n {
            Some(i + 1)
        } else if closed {
            Some(0)
        } else {
            None
        };
        let text = match next {
            Some(j) => format!(
                "import {{ f{j} }} from './f{j}';\nexport function f{i}(x: string): string {{\n  return f{j}(x);\n}}\n"
            ),
            None => format!("export function f{i}(x: string): string {{\n  return x;\n}}\n"),
        };
        write(&root, &format!("src/f{i}.ts"), &text);
    }
    root
}

/// Bytes the taint cache keeps for a project.
fn cache_bytes(root: &Path) -> usize {
    let store = open_database(":memory:").unwrap();
    check(root, &store);
    store
        .list_check_cache("taint")
        .unwrap()
        .iter()
        .map(|r| r.results.len())
        .sum()
}

#[test]
fn the_cache_grows_linearly_with_a_chain_and_a_cycle() {
    for closed in [false, true] {
        let small = cache_bytes(&chain("tinc-grow-a", 20, closed));
        let large = cache_bytes(&chain("tinc-grow-b", 80, closed));
        // four times the files: a closure per file would be sixteen times the bytes
        assert!(large < small * 5, "closed={closed}: {small} -> {large}");
    }
}

#[test]
fn a_source_added_to_the_end_of_a_negative_chain_or_cycle_is_found() {
    for closed in [false, true] {
        let root = chain("tinc-late", 6, closed);
        let store = open_database(":memory:").unwrap();
        let (before, _) = check(&root, &store);
        assert!(before.is_empty(), "{before}");
        write(
            &root,
            "src/f5.ts",
            &format!(
                "import {{ exec }} from 'child_process';\n{}declare const req: {{ body: {{ cmd: string }} }};\nexport function f5(x: string): string {{\n  exec(req.body.cmd);\n  return {};\n}}\n",
                if closed {
                    "import { f0 } from './f0';\n"
                } else {
                    ""
                },
                if closed { "f0(x)" } else { "x" }
            ),
        );
        let (now, analyzed) = check(&root, &store);
        assert_eq!(now, fresh(&root), "closed={closed}");
        assert!(now.contains("src/f5.ts"), "closed={closed}: {now}");
        // f0 only reaches f5 through four callees: its negative answer was stale
        assert!(analyzed.contains(&"src/f0.ts".to_string()), "{analyzed:?}");
    }
}

#[test]
fn removing_a_call_edge_matches_a_fresh_run() {
    let root = project("tinc-edge");
    let store = open_database(":memory:").unwrap();
    let (before, _) = check(&root, &store);
    assert!(before.contains("src/c.ts"));
    replace(&root, "src/b.ts", "  run(x);\n", "");
    let (now, analyzed) = check(&root, &store);
    assert_eq!(now, fresh(&root));
    assert!(!now.contains("src/c.ts"), "{now}");
    assert!(analyzed.contains(&"src/a.ts".to_string()), "{analyzed:?}");
}

/// The sources (file:line) of the findings, sorted.
fn sources(findings: &str) -> Vec<String> {
    let mut out: Vec<String> = findings
        .lines()
        .map(|l| {
            let v = skim_core::js::parse_json(l).unwrap();
            let get =
                |v: &skim_core::js::Value, k: &str| v.as_object().and_then(|o| o.get(k)).cloned();
            let ev = get(&v, "evidence").unwrap();
            let src = get(&ev, "source").unwrap();
            get(&src, "at").unwrap().as_str().unwrap().to_string()
        })
        .collect();
    out.sort();
    out
}

fn ts_calls(label: &str, a: &str, b: &str) -> TmpDir {
    let root = TmpDir::new(label);
    write(
        &root,
        "package.json",
        "{\"name\":\"t\",\"private\":true,\"dependencies\":{\"express\":\"4\"}}\n",
    );
    write(
        &root,
        "tsconfig.json",
        "{\"compilerOptions\":{\"strict\":true,\"module\":\"esnext\",\"moduleResolution\":\"bundler\",\"target\":\"es2022\",\"types\":[],\"esModuleInterop\":true},\"include\":[\"src\"]}\n",
    );
    write(
        &root,
        "src/c.ts",
        "import { exec } from 'child_process';\nexport function run(cmd: string) {\n  exec(cmd);\n}\n",
    );
    write(&root, "src/a.ts", a);
    write(&root, "src/b.ts", b);
    root
}

const TS_ROUTES: &str = "import express from 'express';
import { shadowed, outer, branchExit, paramShadow, pick, kept, overwritten } from './b';
const app = express();
app.post('/s', (req, res) => { shadowed(req.body.cmd); res.send('ok'); });
app.post('/o', (req, res) => { outer(req.body.cmd); res.send('ok'); });
app.post('/e', (req, res) => { branchExit(req.body.cmd, true); res.send('ok'); });
app.post('/p', (req, res) => { paramShadow(req.body.cmd); res.send('ok'); });
app.post('/f', (req, res) => { pick(req.body.cmd, 'safe'); res.send('ok'); });
app.post('/g', (req, res) => { pick('safe', req.body.cmd); res.send('ok'); });
app.post('/k', (req, res) => { kept(req.body.cmd); res.send('ok'); });
app.post('/w', (req, res) => { overwritten(req.body.cmd); res.send('ok'); });
";

const TS_FUNCS: &str = "import { run } from './c';
export function shadowed(x: string) {
  {
    const x = 'safe';
    run(x);
  }
}
export function outer(x: string) {
  const y = x;
  {
    const y = 'safe';
    run(y);
  }
}
export function branchExit(x: string, c: boolean) {
  let v = 'safe';
  if (c) {
    v = x;
    return;
  }
  run(v);
}
export function paramShadow(x: string) {
  const f = (x: string) => run('safe');
  f('a');
}
export function pick(a: string, b: string) {
  run(b);
}
export function kept(x: string) {
  let v = 'safe';
  if (x) { v = x; }
  run(v);
}
export function overwritten(x: string) {
  let v = x;
  v = 'safe';
  run(v);
}
";

#[test]
fn ts_taint_through_real_calls_respects_shadowing_early_exits_and_the_argument_position() {
    let root = ts_calls("tinc-ts-calls", TS_ROUTES, TS_FUNCS);
    let store = open_database(":memory:").unwrap();
    let (found, _) = check(&root, &store);
    // routes are lines 4-11: only the helper reached with the source in the slot it runs (/g, line 9) and the branch
    // that keeps the value (/k, line 10); not the shadowed or overwritten value, the exit, or the unused slot
    assert_eq!(sources(&found), ["src/a.ts:10", "src/a.ts:9"], "{found}");
    assert_eq!(found, fresh(&root));
}

#[test]
fn ts_same_signature_edits_through_real_calls_match_a_fresh_run() {
    let root = ts_calls("tinc-ts-edit", TS_ROUTES, TS_FUNCS);
    let store = open_database(":memory:").unwrap();
    check(&root, &store);
    // the helper now runs its first slot: the other route is the one that reaches it
    replace(&root, "src/b.ts", "  run(b);\n", "  run(a);\n");
    let (now, analyzed) = check(&root, &store);
    assert_eq!(sources(&now), ["src/a.ts:10", "src/a.ts:8"], "{now}");
    assert_eq!(now, fresh(&root));
    assert!(analyzed.contains(&"src/a.ts".to_string()), "{analyzed:?}");
    // a shadow removed: the inner binding no longer hides the parameter
    replace(&root, "src/b.ts", "    const x = 'safe';\n", "");
    let (now, _) = check(&root, &store);
    assert!(sources(&now).contains(&"src/a.ts:4".to_string()), "{now}");
    assert_eq!(now, fresh(&root));
    // an early exit that no longer exits
    replace(
        &root,
        "src/b.ts",
        "    v = x;\n    return;\n",
        "    v = x;\n",
    );
    let (now, _) = check(&root, &store);
    assert!(sources(&now).contains(&"src/a.ts:6".to_string()), "{now}");
    assert_eq!(now, fresh(&root));
}

const PY_APP: &str = "from flask import request
from .repo import shadow, branch, pick, keep

def v_shadow(cursor):
    shadow(cursor, request.args.get('a'))

def v_branch(cursor):
    branch(cursor, request.args.get('b'), True)

def v_first(cursor):
    pick(cursor, request.args.get('c'), 'safe')

def v_second(cursor):
    pick(cursor, 'safe', request.args.get('d'))

def v_keep(cursor):
    keep(cursor, request.args.get('e'), False)
";

const PY_REPO: &str = "def shadow(cursor, name):
    name = 'safe'
    cursor.execute('SELECT ' + name)

def branch(cursor, name, ok):
    q = 'safe'
    if ok:
        q = name
        return
    cursor.execute('SELECT ' + q)

def pick(cursor, a, b):
    cursor.execute('SELECT ' + b)

def keep(cursor, name, ok):
    q = 'safe'
    if ok:
        q = name
    cursor.execute('SELECT ' + q)
";

fn py_calls(label: &str) -> TmpDir {
    let root = TmpDir::new(label);
    write(&root, "py/__init__.py", "");
    write(&root, "py/app.py", PY_APP);
    write(&root, "py/repo.py", PY_REPO);
    root
}

#[test]
fn python_taint_through_real_calls_respects_shadowing_early_exits_and_the_argument_position() {
    let root = py_calls("tinc-py-calls");
    let store = open_database(":memory:").unwrap();
    let (found, _) = check(&root, &store);
    assert_eq!(sources(&found), ["py/app.py:14", "py/app.py:17"], "{found}");
    assert_eq!(found, fresh(&root));
    // the helper now runs its first slot, and the early exit is removed
    replace(&root, "py/repo.py", "'SELECT ' + b)", "'SELECT ' + a)");
    replace(
        &root,
        "py/repo.py",
        "        q = name\n        return\n",
        "        q = name\n",
    );
    let (now, analyzed) = check(&root, &store);
    assert_eq!(
        sources(&now),
        ["py/app.py:11", "py/app.py:17", "py/app.py:8"],
        "{now}"
    );
    assert_eq!(now, fresh(&root));
    assert!(analyzed.contains(&"py/app.py".to_string()), "{analyzed:?}");
}

#[test]
fn property_writes_join_and_overwrite_without_tainting_siblings_in_both_frontends() {
    let root = ts_calls(
        "tinc-property-join",
        "import express from 'express';
import { run } from './c';
const app = express();
app.post('/p', (req, res) => {
  const box = { cmd: 'safe', other: 'safe' };
  if (req.query.flag) box.cmd = req.body.cmd;
  run(box.other);
  run(box.cmd);
  box.cmd = 'safe';
  run(box.cmd);
});",
        "export {};",
    );
    write(
        &root,
        "py/app.py",
        "from flask import request

def view(cursor, box, flag):
    box.cmd = 'safe'
    box.other = 'safe'
    if flag:
        box.cmd = request.args.get('q')
    cursor.execute('SELECT ' + box.other)
    cursor.execute('SELECT ' + box.cmd)
    box.cmd = 'safe'
    cursor.execute('SELECT ' + box.cmd)
",
    );
    let store = open_database(":memory:").unwrap();
    let (before, _) = check(&root, &store);
    assert_eq!(sources(&before), ["py/app.py:7", "src/a.ts:6"], "{before}");
    replace(&root, "src/a.ts", "run(box.cmd);", "run(box.other);");
    replace(
        &root,
        "py/app.py",
        "'SELECT ' + box.cmd",
        "'SELECT ' + box.other",
    );
    let (after, _) = check(&root, &store);
    assert!(after.is_empty(), "{after}");
    assert_eq!(after, fresh(&root));
}

/// A project without a finding: a caller, its callee, the callee's callee and a file apart.
fn quiet(label: &str) -> TmpDir {
    let root = TmpDir::new(label);
    for (path, text) in [
        ("py/__init__.py", ""),
        (
            "py/app.py",
            "from flask import request\nfrom .repo import find\n\ndef view(cursor):\n    find(cursor, request.args.get('n'))\n",
        ),
        (
            "py/repo.py",
            "from .run import run\n\ndef find(cursor, name):\n    run(cursor, name)\n",
        ),
        ("py/run.py", "def run(cursor, q):\n    return 1\n"),
        ("py/other.py", "def other(x):\n    return x\n"),
    ] {
        write(&root, path, text);
    }
    root
}

/// Checks the project, applies the edit, and checks it again on an empty index beside the first: the findings, which
/// must be those of a run alone, and the files analyzed.
fn beside_after(label: &str, edit: impl Fn(&Path)) -> (String, Vec<String>) {
    let root = quiet(label);
    let first = open_database(":memory:").unwrap();
    assert_eq!(
        check(&root, &first).0,
        "",
        "{label}: the first run is clean"
    );
    edit(&root);
    let second = open_database(":memory:").unwrap();
    let (now, analyzed) = check_beside(&root, &second, Some(&first));
    assert_eq!(now, fresh(&root), "{label}: another answer than alone");
    // what was taken over is kept: the next run analyzes nothing, and gives the same
    assert_eq!(check(&root, &second), (now.clone(), vec![]), "{label}");
    (now, analyzed)
}

const SINK: &str = "def run(cursor, q):\n    cursor.execute('SELECT ' + q)\n";

#[test]
fn an_index_beside_leaves_only_what_differs_to_analyze() {
    let (_, none) = beside_after("tbes-same", |_| {});
    assert!(none.is_empty(), "{none:?}");
    let (_, one) = beside_after("tbes-apart", |root| {
        replace(root, "py/other.py", "return x", "return x + 1");
    });
    assert_eq!(one, ["py/other.py"]);
    let (_, readers) = beside_after("tbes-callee", |root| {
        replace(
            root,
            "py/repo.py",
            "    run(",
            "    name = name + 'x'\n    run(",
        );
    });
    assert_eq!(readers, ["py/app.py", "py/repo.py"]);
    let (found, all) = beside_after("tbes-sink", |root| write(root, "py/run.py", SINK));
    assert!(found.contains("py/run.py"), "{found}");
    assert_eq!(all, ["py/app.py", "py/repo.py", "py/run.py"]);
}

#[test]
fn an_index_beside_with_other_files_or_calls_gives_the_answer_of_a_run_alone() {
    // a callee that did not exist: the text of its caller is the same
    let root = quiet("tbes-late");
    std::fs::remove_file(root.join("py/run.py")).unwrap();
    let first = open_database(":memory:").unwrap();
    assert_eq!(check(&root, &first).0, "");
    write(&root, "py/run.py", SINK);
    let second = open_database(":memory:").unwrap();
    let (now, analyzed) = check_beside(&root, &second, Some(&first));
    assert_eq!(now, fresh(&root));
    assert!(now.contains("py/run.py"), "{now}");
    assert!(analyzed.contains(&"py/app.py".to_string()), "{analyzed:?}");
    // and the other way round: it is gone
    let third = open_database(":memory:").unwrap();
    std::fs::remove_file(root.join("py/run.py")).unwrap();
    let (now, _) = check_beside(&root, &third, Some(&second));
    assert_eq!(now, fresh(&root));

    let (found, _) = beside_after("tbes-caller", |root| {
        write(
            root,
            "py/new.py",
            "from flask import request\nfrom .last import last\n\ndef new(cursor):\n    last(cursor, request.args.get('z'))\n",
        );
        write(root, "py/last.py", &SINK.replace("run", "last"));
    });
    assert!(found.contains("py/last.py"), "{found}");
    let (found, _) = beside_after("tbes-import", |root| {
        write(root, "py/sql.py", SINK);
        replace(root, "py/repo.py", "from .run", "from .sql");
    });
    assert!(found.contains("py/sql.py"), "{found}");
    let (found, _) = beside_after("tbes-rename", |root| {
        std::fs::remove_file(root.join("py/run.py")).unwrap();
        write(root, "py/sql.py", SINK);
        replace(root, "py/repo.py", "from .run", "from .sql");
    });
    assert!(found.contains("py/sql.py"), "{found}");
    // a package in the place of the module: neither the text of the caller nor that of the module changed
    beside_after("tbes-package", |root| {
        write(root, "py/run/__init__.py", SINK)
    });
    let (_, analyzed) = beside_after("tbes-settings", |root| {
        write(
            root,
            ".skim-rules.yaml",
            "taint:\n  - id: audit\n    severity: warning\n    sources: [{ pattern: \"^readTicket$\" }]\n    sinks: [{ pattern: \"^audit$\", arg: 0 }]\n",
        );
    });
    assert_eq!(
        analyzed.len(),
        5,
        "other rules analyze every file: {analyzed:?}"
    );
}

/// An edge that cannot be read, after others that can: no file is taken over on what was read before it.
#[test]
fn an_index_beside_with_an_unreadable_edge_is_as_none() {
    let root = quiet("tbes-edge");
    let first = open_database(":memory:").unwrap();
    assert_eq!(check(&root, &first).0, "");
    first
        .db
        .execute_batch(
            "CREATE TABLE loose AS SELECT * FROM edges;
             DROP TABLE edges;
             ALTER TABLE loose RENAME TO edges;
             UPDATE edges SET prov_start_line = 'x' WHERE kind = 'calls' AND prov_file = 'py/repo.py';",
        )
        .unwrap();
    assert_eq!(first.db.changes(), 1);
    let second = open_database(":memory:").unwrap();
    let (now, analyzed) = check_beside(&root, &second, Some(&first));
    assert_eq!((now.as_str(), analyzed.len()), ("", 5), "{analyzed:?}");
}

/// A row taken over keeps the files its analysis read: a later edit to one of them is seen.
#[test]
fn a_row_taken_over_is_refused_when_a_file_it_read_changes_later() {
    let root = quiet("tbes-later");
    let first = open_database(":memory:").unwrap();
    assert_eq!(check(&root, &first).0, "");
    let second = open_database(":memory:").unwrap();
    let taken = check_beside(&root, &second, Some(&first));
    assert_eq!(taken, (String::new(), vec![]), "every row is taken over");
    write(&root, "py/run.py", SINK);
    let (now, analyzed) = check(&root, &second);
    assert!(now.contains("py/run.py"), "{now}");
    assert_eq!(now, fresh(&root));
    assert_eq!(analyzed, ["py/app.py", "py/repo.py", "py/run.py"]);
}

#[test]
fn a_finding_is_not_taken_over_and_a_broken_index_beside_is_as_none() {
    let root = quiet("tbes-found");
    write(&root, "py/run.py", SINK);
    let first = open_database(":memory:").unwrap();
    let (found, _) = check(&root, &first);
    assert!(!found.is_empty());
    let second = open_database(":memory:").unwrap();
    let (now, analyzed) = check_beside(&root, &second, Some(&first));
    assert_eq!(now, found);
    // the row of a file with a finding holds what its own index conceals of it
    assert_eq!(analyzed, ["py/app.py"]);
    first.db.execute_batch("DROP TABLE check_cache").unwrap();
    let third = open_database(":memory:").unwrap();
    let (now, analyzed) = check_beside(&root, &third, Some(&first));
    assert_eq!((now, analyzed.len()), (found, 5));
}
