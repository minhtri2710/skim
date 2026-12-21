//! Function summaries of the syntax taint analyzer (summary.rs): built on demand, reused with the same bindings,
//! kept apart for different ones, never leaking a cut run into another file, and replaying hits under the frames of the
//! call that reuses them.

use std::path::Path;

use super::summary::Stats;
use super::taint_model::TaintHit;
use super::taint_syntax::{CallSites, SyntaxTaintAnalyzer};
use crate::rules::taint_catalog::compile_taint;
use crate::tmpdir::TmpDir;

struct Project {
    dir: TmpDir,
    ws: crate::workspace::Workspace,
    sites: CallSites,
}

fn project(label: &str, files: &[(&str, &str)]) -> Project {
    let dir = TmpDir::new(label);
    for (f, t) in files {
        let p = Path::new(dir.str()).join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, t).unwrap();
    }
    let ws = crate::workspace::load_workspace(dir.str()).unwrap();
    let store = crate::store::open_database(":memory:").unwrap();
    crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native).unwrap();
    let mut edges = store.list_edges(Some("calls")).unwrap();
    edges.extend(store.list_edges(Some("instantiates")).unwrap());
    let sites = CallSites::new(edges, store.list_symbols(None).unwrap());
    Project { dir, ws, sites }
}

impl Project {
    /// The hits of each file, analyzed in order by one analyzer, and its counters at the end.
    fn analyze(&self, files: &[&str]) -> (Vec<Vec<TaintHit>>, Stats) {
        let cfg = compile_taint(&self.ws.config).unwrap();
        let root = self.dir.str().to_string();
        let mut analyzer = SyntaxTaintAnalyzer::new(&cfg, &self.sites, move |f| {
            std::fs::read_to_string(Path::new(&root).join(f)).map_err(|e| e.to_string())
        });
        let hits = files
            .iter()
            .map(|f| analyzer.analyze_file(f, "python").unwrap())
            .collect();
        (hits, analyzer.stats())
    }
}

fn shown(hits: &[TaintHit]) -> Vec<String> {
    hits.iter().map(|h| format!("{h:?}")).collect()
}

const LIB: &str = "from flask import request

def fetch(cursor):
    cursor.execute('SELECT ' + request.args.get('q'))

def unused(cursor):
    cursor.execute('SELECT 1')
";

fn calls_fetch(name: &str) -> String {
    format!("from .lib import fetch\n\ndef {name}(cursor):\n    fetch(cursor)\n")
}

#[test]
fn a_function_nobody_reached_is_not_summarized() {
    let one = calls_fetch("one");
    let p = project(
        "sum-demand",
        &[
            ("py/__init__.py", ""),
            ("py/lib.py", LIB),
            ("py/one.py", &one),
        ],
    );
    let (hits, stats) = p.analyze(&["py/one.py"]);
    // one() and fetch(): the unused function of lib.py is never walked
    assert_eq!(stats.walked, 2);
    assert_eq!(hits[0].len(), 1);
    let frames: Vec<usize> = hits[0][0].frames.iter().map(|f| f.at).collect();
    assert_eq!(frames, [4, 4]);
}

#[test]
fn another_file_reuses_a_summary_and_gets_its_hits_under_its_own_frames() {
    let (one, two) = (calls_fetch("one"), calls_fetch("two"));
    let p = project(
        "sum-reuse",
        &[
            ("py/__init__.py", ""),
            ("py/lib.py", LIB),
            ("py/one.py", &one),
            ("py/two.py", &two),
        ],
    );
    let (both, stats) = p.analyze(&["py/one.py", "py/two.py"]);
    assert_eq!(stats.reused_across_files, 1);
    assert_eq!(stats.walked, 3, "one, two and fetch walked once");
    let (alone, _) = p.analyze(&["py/two.py"]);
    assert_eq!(shown(&both[1]), shown(&alone[0]));
    assert_eq!(both[1].len(), 1);
    assert_eq!(both[1][0].frames[0].file, "py/two.py");
}

#[test]
fn different_bindings_are_summarized_apart_and_the_same_ones_once() {
    let p = project(
        "sum-bindings",
        &[(
            "app.py",
            "from flask import request

def run(cursor, x):
    cursor.execute(x)

def handler(cursor):
    run(cursor, 'SELECT 1')
    run(cursor, request.args.get('q'))
    run(cursor, 'SELECT 2')
    run(cursor, request.args.get('q'))
",
        )],
    );
    let (hits, stats) = p.analyze(&["app.py"]);
    // run() with a clean value never hits; with the tainted ones it hits once per source line, whatever the
    // summaries of the clean calls say; the repeat of the clean call is served from its summary
    let at: Vec<&str> = hits[0].iter().map(|h| h.trace.at.as_str()).collect();
    assert_eq!(at, ["app.py:8", "app.py:10"]);
    // run as a root, handler, and run for the clean value and for each of the two sources
    assert_eq!(stats.walked, 5, "{stats:?}");
    assert_eq!(stats.reused_in_file, 1, "{stats:?}");
}

#[test]
fn recursion_ends_and_its_runs_are_not_shared() {
    let walk = "from flask import request

def walk(cursor, n):
    if n:
        step(cursor, n - 1)
    cursor.execute(request.args.get('q'))

def step(cursor, n):
    walk(cursor, n)
";
    let (a, b) = (
        "from .walk import walk\n\ndef a(cursor):\n    walk(cursor, 3)\n",
        "from .walk import walk\n\ndef b(cursor):\n    walk(cursor, 3)\n",
    );
    let p = project(
        "sum-recursion",
        &[
            ("py/__init__.py", ""),
            ("py/walk.py", walk),
            ("py/a.py", a),
            ("py/b.py", b),
        ],
    );
    let (both, stats) = p.analyze(&["py/a.py", "py/b.py"]);
    assert_eq!(stats.reused_across_files, 0, "{stats:?}");
    let (alone, _) = p.analyze(&["py/b.py"]);
    assert_eq!(shown(&both[1]), shown(&alone[0]));
    assert!(!both[1].is_empty());
}

#[test]
fn a_run_cut_by_the_depth_limit_is_not_reused_where_it_would_go_deeper() {
    let mut chain = String::from("from flask import request\n\n");
    for i in 0..7 {
        chain.push_str(&format!("def c{i}(cursor):\n    c{}(cursor)\n\n", i + 1));
    }
    chain.push_str("def c7(cursor):\n    cursor.execute(request.args.get('q'))\n");
    let imports = |names: &str| format!("from .chain import {names}\n\n");
    let (a, b) = (
        format!("{}def a(cursor):\n    c0(cursor)\n", imports("c0")),
        format!("{}def b(cursor):\n    c4(cursor)\n", imports("c4")),
    );
    let p = project(
        "sum-depth",
        &[
            ("py/__init__.py", ""),
            ("py/chain.py", &chain),
            ("py/a.py", &a),
            ("py/b.py", &b),
        ],
    );
    let (both, _) = p.analyze(&["py/a.py", "py/b.py"]);
    assert!(both[0].is_empty(), "a reaches c7 below the depth limit");
    let (alone, _) = p.analyze(&["py/b.py"]);
    assert_eq!(alone[0].len(), 1, "b reaches c7 within the limit");
    assert_eq!(shown(&both[1]), shown(&alone[0]));
}
