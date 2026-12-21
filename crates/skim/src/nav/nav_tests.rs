//! Navigation commands over fixtures (test/nav.test.ts, test/map.test.ts).

use std::path::{Path, PathBuf};

use super::compare::compare;
use super::context::NavContext;
use super::deps::deps;
use super::discover::{DiscoverIn, DiscoverOptions, discover};
use super::map::repo_map;
use super::outline::outline;
use super::overview::overview;
use super::regions::{RegionKind, regions_of};
use super::show::{parse_show_targets, show};
use crate::error::Error;
use crate::slice::graph::CallGraph;
use crate::store::Store;
use crate::tmpdir::TmpDir;
use crate::workspace::Workspace;
use skim_core::js::Value;
use skim_core::output::packet::{Packet, Surface, estimate_tokens, render_text};

pub(crate) fn fixture(name: &str) -> String {
    std::fs::canonicalize(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test/fixtures")
            .join(name),
    )
    .unwrap()
    .to_string_lossy()
    .into_owned()
}

pub(crate) fn indexed(root: &str) -> (Workspace, Store) {
    let ws = crate::workspace::load_workspace(root).unwrap();
    let store = crate::store::open_database(":memory:").unwrap();
    crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native).unwrap();
    (ws, store)
}

pub(crate) fn at<'a>(v: &'a Value, path: &[&str]) -> &'a Value {
    path.iter().fold(v, |v, k| match v {
        Value::Array(a) => &a[k.parse::<usize>().unwrap()],
        other => other
            .as_object()
            .and_then(|o| o.get(k))
            .unwrap_or_else(|| panic!("no {k}")),
    })
}

fn texts(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect()
}

pub(crate) fn pluck(v: &Value, key: &str) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| at(x, &[key]).as_str().unwrap().to_string())
        .collect()
}

fn is_target_error<T>(r: Result<T, Error>) -> bool {
    matches!(r, Err(Error::Target(_)))
}

fn titles(p: &Packet) -> Vec<String> {
    p.sections.iter().map(|s| s.title.clone()).collect()
}

macro_rules! fixture_ctx {
    ($name:expr, $ctx:ident) => {
        let (ws, store) = indexed(&fixture($name));
        let graph = CallGraph::new(&store);
        let $ctx = NavContext::new(&store, &ws, &graph);
    };
}

#[test]
fn outline_of_markdown_skips_front_matter_and_fences() {
    fixture_ctx!("poly", ctx);
    let p = outline(&ctx, "docs/guide.md").unwrap();
    assert_eq!(at(&p.data, &["format"]).as_str(), Some("markdown"));
    let h = at(&p.data, &["headings"]);
    let got: Vec<(i64, String, String)> = h
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            (
                at(x, &["level"]).as_f64().unwrap() as i64,
                at(x, &["text"]).as_str().unwrap().into(),
                at(x, &["lines"]).as_str().unwrap().into(),
            )
        })
        .collect();
    let want: Vec<(i64, String, String)> = [
        (1, "Shop", "5-29"),
        (2, "Install", "9-16"),
        (2, "Payments", "18-24"),
        (3, "Retries", "22-24"),
        (2, "Operations", "26-29"),
    ]
    .iter()
    .map(|(l, t, r)| (*l, t.to_string(), r.to_string()))
    .collect();
    assert_eq!(got, want);
}

#[test]
fn outline_of_yaml_gives_keys_to_depth_two() {
    fixture_ctx!("poly", ctx);
    let p = outline(&ctx, "config/app.yaml").unwrap();
    assert_eq!(at(&p.data, &["format"]).as_str(), Some("keys"));
    let keys = at(&p.data, &["keys"])
        .as_array()
        .unwrap()
        .iter()
        .map(|k| {
            format!(
                "{}={}@{}",
                at(k, &["path"]).as_str().unwrap(),
                at(k, &["value"]).as_str().unwrap(),
                at(k, &["lines"]).as_str().unwrap()
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        [
            "server={2 keys}@1-3",
            "server.port=8080@2-2",
            "server.host=0.0.0.0@3-3",
            "queues={2 keys}@4-7",
            "queues.payments={1 key}@5-6",
            "queues.orders=orders.created@7-7",
            "features=[2 items]@8-8"
        ]
    );
}

#[test]
fn outline_of_other_text_falls_back_to_numbered_lines() {
    fixture_ctx!("poly", ctx);
    let p = outline(&ctx, "go/go.mod").unwrap();
    assert_eq!(at(&p.data, &["format"]).as_str(), Some("text"));
    assert_eq!(p.sections[0].lines[0], "1| module example.com/shop");
    assert!(is_target_error(outline(&ctx, "nope.md")));
}

#[test]
fn show_markdown_section_runs_to_the_next_heading_of_the_same_level() {
    fixture_ctx!("poly", ctx);
    let p = show(&ctx, "docs/guide.md:Payments").unwrap();
    let part = at(&p.data, &["parts", "0"]);
    assert_eq!(
        (
            at(part, &["target"]).as_str(),
            at(part, &["start"]).as_f64(),
            at(part, &["end"]).as_f64(),
            at(part, &["kind"]).as_str()
        ),
        (
            Some("docs/guide.md:Payments"),
            Some(18.0),
            Some(24.0),
            Some("heading")
        )
    );
    assert_eq!(
        p.sections[0].lines.last().unwrap(),
        "24| Providers retry failed deliveries."
    );
}

#[test]
fn show_comma_lists_mix_ranges_symbols_and_keys() {
    fixture_ctx!("poly", ctx);
    let p = show(
        &ctx,
        "py/app/db.py:3-4,8-9,py/app/ledger.py:total,config/app.yaml:queues.payments",
    )
    .unwrap();
    let parts: Vec<(String, i64, i64, String)> = at(&p.data, &["parts"])
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            (
                at(x, &["target"]).as_str().unwrap().into(),
                at(x, &["start"]).as_f64().unwrap() as i64,
                at(x, &["end"]).as_f64().unwrap() as i64,
                at(x, &["kind"]).as_str().unwrap().into(),
            )
        })
        .collect();
    let want = [
        ("py/app/db.py:3-4", 3, 4, "lines"),
        ("py/app/db.py:8-9", 8, 9, "lines"),
        ("py/app/ledger.py:total", 5, 6, "symbol function"),
        ("config/app.yaml:queues.payments", 5, 6, "key"),
    ];
    assert_eq!(
        parts,
        want.iter()
            .map(|(a, b, c, d)| (a.to_string(), *b, *c, d.to_string()))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        p.sections[1].lines,
        [
            "8|     def save(self, order):",
            "9|         self._validate(order)"
        ]
    );
}

#[test]
fn commas_inside_angle_brackets_belong_to_one_target() {
    fixture_ctx!("poly", ctx);
    let t = parse_show_targets("src/a.ts:Box<K, V>.get,src/b.ts:3-4,7", &ctx).unwrap();
    assert_eq!(t.len(), 2);
    assert_eq!(
        (t[0].file.as_str(), t[0].name.as_deref()),
        ("src/a.ts", Some("Box<K, V>.get"))
    );
    let r = t[1].ranges.as_ref().unwrap();
    assert_eq!(
        (
            t[1].file.as_str(),
            r.iter().map(|x| (x.start, x.end)).collect::<Vec<_>>()
        ),
        ("src/b.ts", vec![(3, 4), (7, 7)])
    );
    assert!(is_target_error(parse_show_targets("3-4", &ctx)));
}

#[test]
fn a_budget_compacts_long_output_and_keeps_header_and_next_lines() {
    fixture_ctx!("poly", ctx);
    let p = show(&ctx, "docs/guide.md").unwrap();
    let text = render_text(&p, Surface::Cli, Some(80));
    assert!(estimate_tokens(&text) <= 80);
    assert!(text.contains("caveat: output compacted to fit a budget of 80 tokens"));
    assert!(skim_core::re!(r"\.\.\. \d+ lines omitted").test(&text));
    assert!(text.contains("skim outline docs/guide.md"));
}

fn opts(within: DiscoverIn, scope: &str) -> DiscoverOptions<'_> {
    DiscoverOptions {
        within,
        regex: false,
        scope,
        embed: None,
    }
}

fn hits(p: &Packet) -> Vec<(String, String)> {
    at(&p.data, &["text"])
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                at(h, &["target"]).as_str().unwrap().into(),
                at(h, &["region"]).as_str().unwrap().into(),
            )
        })
        .collect()
}

#[test]
fn discover_classifies_text_hits() {
    fixture_ctx!("poly", ctx);
    let comments = discover(&ctx, "reconcile", &opts(DiscoverIn::Comments, ""))
        .unwrap()
        .packet;
    assert_eq!(
        hits(&comments),
        [("py/app/ledger.py:1".to_string(), "comment".to_string())]
    );
    let all = discover(&ctx, "reconcile", &opts(DiscoverIn::All, ""))
        .unwrap()
        .packet;
    assert_eq!(
        hits(&all),
        [
            ("docs/guide.md:20".to_string(), "text".to_string()),
            ("py/app/ledger.py:1".to_string(), "comment".to_string())
        ]
    );
    let strings = discover(&ctx, "ledger", &opts(DiscoverIn::Strings, "py"))
        .unwrap()
        .packet;
    assert_eq!(
        hits(&strings).into_iter().map(|h| h.0).collect::<Vec<_>>(),
        ["py/app/ledger.py:2"]
    );
    assert!(at(&strings.data, &["files"]).as_array().unwrap().is_empty());
}

#[test]
fn discover_orders_symbols_paths_text_and_scope_narrows() {
    fixture_ctx!("poly", ctx);
    let p = discover(&ctx, "store", &opts(DiscoverIn::All, "go"))
        .unwrap()
        .packet;
    assert_eq!(
        titles(&p)
            .iter()
            .map(|t| t.split(' ').next().unwrap().to_string())
            .collect::<Vec<_>>(),
        ["Symbols", "Files", "Text"]
    );
    assert_eq!(
        at(&p.data, &["symbols", "0", "target"]).as_str(),
        Some("go/store/store.go:Store")
    );
    assert_eq!(texts(at(&p.data, &["files"])), ["go/store/store.go"]);
    assert!(
        pluck(at(&p.data, &["text"]), "file")
            .iter()
            .all(|f| f.starts_with("go/"))
    );
}

#[test]
fn discover_zero_matches_print_try_hints() {
    fixture_ctx!("poly", ctx);
    let p = discover(&ctx, "normalise", &opts(DiscoverIn::Code, ""))
        .unwrap()
        .packet;
    assert!(p.sections[0].lines.contains(&"Try:".to_string()));
    assert!(
        p.sections[0]
            .lines
            .contains(&"  skim discover normalize   (similar symbol name)".to_string())
    );
    assert!(is_target_error(discover(
        &ctx,
        "(",
        &DiscoverOptions {
            within: DiscoverIn::All,
            regex: true,
            scope: "",
            embed: None,
        }
    )));
}

#[test]
fn ts_scanner_separates_template_text_substitutions_regexes_and_comments() {
    // a template literal with a substitution, spelled with escapes: backtick \u{60}, dollar \u{24}
    let src = "const a = \u{60}x\u{24}{b}y\u{60}; // note\nconst r = /\\/x/; n = a / 2;";
    let r = regions_of("a.ts", src);
    let at = |s: &str| r.kind_at(skim_core::js::utf16_len(&src[..src.find(s).unwrap()]));
    assert_eq!(
        [
            at("x\u{24}{"),
            at("b}"),
            at("y\u{60}"),
            at("note"),
            at("/x/"),
            at("/ 2")
        ],
        [
            RegionKind::String,
            RegionKind::Code,
            RegionKind::String,
            RegionKind::Comment,
            RegionKind::Code,
            RegionKind::Code
        ]
    );
}

#[test]
fn deps_lists_project_imports_external_modules_and_dependents() {
    fixture_ctx!("poly", ctx);
    let d = deps(&ctx, "py/app/db.py").unwrap().data;
    assert!(at(&d, &["imports"]).as_array().unwrap().is_empty());
    assert_eq!(pluck(at(&d, &["external"]), "module"), ["sqlite3"]);
    assert_eq!(
        pluck(at(&d, &["dependents"]), "file"),
        ["py/app/service.py"]
    );
    assert_eq!(
        pluck(
            at(&deps(&ctx, "go/main.go").unwrap().data, &["imports"]),
            "file"
        ),
        ["go/store/store.go"]
    );
}

#[test]
fn overview_counts_languages_and_lists_entry_points_and_effects() {
    fixture_ctx!("poly", ctx);
    let p = overview(&ctx, "py").unwrap();
    let project = at(&p.data, &["projects", "0"]);
    let lang = at(project, &["languages", "0"]);
    assert_eq!(
        (
            at(lang, &["language"]).as_str(),
            at(lang, &["files"]).as_f64(),
            at(lang, &["depth"]).as_str()
        ),
        (Some("python"), Some(9.0), Some("syntax"))
    );
    assert_eq!(
        pluck(at(project, &["entryPoints"]), "detail"),
        [
            "GET /payments",
            "POST /webhooks/stripe",
            "celery:notify",
            "ALL /webhooks/refund"
        ]
    );
    let fx: Vec<(String, i64, i64)> = at(project, &["effects"])
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                at(e, &["kind"]).as_str().unwrap().into(),
                at(e, &["count"]).as_f64().unwrap() as i64,
                at(e, &["nonIdempotent"]).as_f64().unwrap() as i64,
            )
        })
        .collect();
    assert_eq!(
        fx,
        [
            ("db-read".to_string(), 1, 0),
            ("db-write".to_string(), 3, 2),
            ("http-out".to_string(), 1, 1)
        ]
    );
}

#[test]
fn compare_shows_distinct_callees_and_effects() {
    fixture_ctx!("poly", ctx);
    let d = compare(
        &ctx,
        "py/hooks/stripe.py:stripe_webhook",
        "py/hooks/stripe.py:list_payments",
    )
    .unwrap()
    .data;
    assert_eq!(
        texts(at(&d, &["a", "callees"])),
        ["py/hooks/stripe.py:record_payment"]
    );
    assert!(at(&d, &["b", "callees"]).as_array().unwrap().is_empty());
    assert_eq!(
        texts(at(&d, &["a", "effects"])),
        ["db-write insert payments"]
    );
    assert_eq!(
        texts(at(&d, &["b", "effects"])),
        ["db-read select payments (idempotent)"]
    );
}

const IMPORTERS_OF_DB: [&str; 4] = [
    "src/consumers/payment.ts",
    "src/routes/orders.ts",
    "src/routes/webhooks.ts",
    "src/ui/view.ts",
];

fn map_files(p: &Packet) -> Vec<String> {
    pluck(at(&p.data, &["files"]), "file")
}

fn omitted(p: &Packet) -> i64 {
    at(&p.data, &["omitted"]).as_f64().unwrap() as i64
}

#[test]
fn map_focus_ranks_the_file_first_then_its_users() {
    fixture_ctx!("app", ctx);
    let p = repo_map(&ctx, Some("src/db.ts"), 4000).unwrap();
    let files = map_files(&p);
    assert_eq!(at(&p.data, &["personalization"]).as_str(), Some("focus"));
    assert_eq!(files[0], "src/db.ts");
    let mut next: Vec<String> = files[1..5].to_vec();
    next.sort();
    assert_eq!(next, IMPORTERS_OF_DB);
    assert_eq!(omitted(&p), 0);
    let mut syms = pluck(at(&p.data, &["files", "0", "symbols"]), "target");
    syms.sort();
    assert_eq!(
        syms,
        [
            "src/db.ts:findOrder",
            "src/db.ts:pool",
            "src/db.ts:prisma",
            "src/db.ts:saveOrder"
        ]
    );
}

#[test]
fn map_symbol_focus_puts_the_symbol_first() {
    fixture_ctx!("app", ctx);
    let p = repo_map(&ctx, Some("src/db.ts:findOrder"), 4000).unwrap();
    assert_eq!(
        at(&p.data, &["files", "0", "symbols", "0", "target"]).as_str(),
        Some("src/db.ts:findOrder")
    );
}

#[test]
fn map_stays_within_the_budget_on_both_surfaces() {
    fixture_ctx!("app", ctx);
    for budget in [120usize, 250, 400] {
        let p = repo_map(&ctx, Some("src/db.ts"), budget).unwrap();
        assert!(estimate_tokens(&render_text(&p, Surface::Cli, None)) <= budget);
        assert!(estimate_tokens(&render_text(&p, Surface::Mcp, None)) <= budget);
        assert!(omitted(&p) > 0);
        assert!(
            p.caveats
                .iter()
                .any(|c| c.starts_with(&format!("{} lower-ranked files left out", omitted(&p))))
        );
    }
    assert!(
        map_files(&repo_map(&ctx, Some("src/db.ts"), 250).unwrap()).len()
            > map_files(&repo_map(&ctx, Some("src/db.ts"), 120).unwrap()).len()
    );
}

#[test]
fn map_runs_are_identical() {
    fixture_ctx!("app", ctx);
    let a = repo_map(&ctx, Some("src/db.ts"), 600).unwrap();
    let b = repo_map(&ctx, Some("src/db.ts"), 600).unwrap();
    assert_eq!(
        render_text(&a, Surface::Cli, None),
        render_text(&b, Surface::Cli, None)
    );
    assert_eq!(a.data, b.data);
}

pub(crate) fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let name = e.file_name().to_string_lossy().to_string();
        if name == ".skim" {
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            copy(&e.path(), &to.join(&name));
        } else {
            std::fs::copy(e.path(), to.join(&name)).unwrap();
        }
    }
}

#[test]
fn map_without_a_focus_follows_working_tree_changes() {
    let root = TmpDir::canonical("map");
    copy(&PathBuf::from(fixture("app")), &root);
    let git = |args: &[&str]| {
        let o = std::process::Command::new("git")
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .current_dir(&root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "chore: base"]);
    let r = root.to_string_lossy().into_owned();
    {
        let (ws, store) = indexed(&r);
        let graph = CallGraph::new(&store);
        let ctx = NavContext::new(&store, &ws, &graph);
        assert_eq!(
            at(
                &repo_map(&ctx, None, 4000).unwrap().data,
                &["personalization"]
            )
            .as_str(),
            Some("none")
        );
    }
    let f = root.join("src/domain/pricing.ts");
    let text = std::fs::read_to_string(&f).unwrap();
    std::fs::write(&f, format!("// edited\n{text}")).unwrap();
    let (ws, store) = indexed(&r);
    let graph = CallGraph::new(&store);
    let ctx = NavContext::new(&store, &ws, &graph);
    let changed = repo_map(&ctx, None, 4000).unwrap();
    assert_eq!(
        at(&changed.data, &["personalization"]).as_str(),
        Some("changed")
    );
    assert_eq!(map_files(&changed)[0], "src/domain/pricing.ts");
}

#[test]
fn map_unknown_focus_file_is_a_target_error() {
    fixture_ctx!("app", ctx);
    match repo_map(&ctx, Some("src/nope.ts"), 500) {
        Err(Error::Target(m)) => assert!(m.contains("not an indexed source file"), "{m}"),
        _ => panic!("expected a target error"),
    }
}

/// A small polyglot workspace for ranked search: doc comments in several languages, a duplicate name, a call cycle
/// and FTS5 syntax in a comment.
const SEARCH_FILES: &[(&str, &str)] = &[
    (
        "py/storage.py",
        "class BlobStore:\n    def remove_blob(self, key: str) -> None:\n        \"\"\"Delete an object from the bucket by its key.\"\"\"\n        self._client.delete(key)\n\n\ndef tính_tổng(values):\n    \"\"\"Tính tổng các khoản thanh toán.\"\"\"\n    return sum(values)\n",
    ),
    (
        "go/queue.go",
        "package queue\n\n// Enqueue schedules a job to run later, retrying on failure.\nfunc Enqueue(name string) error {\n\treturn nil\n}\n",
    ),
    (
        "java/Invoice.java",
        "public class Invoice {\n    // 請求書をPDFに変換する\n    public byte[] renderPdf() {\n        return new byte[0];\n    }\n}\n",
    ),
    (
        "ts/cycle.ts",
        "/** Ping half of a mutual recursion. */\nexport function ping(n: number): number {\n  return n > 0 ? pong(n - 1) : 0;\n}\n\n/** Pong half of a mutual recursion. */\nexport function pong(n: number): number {\n  return n > 0 ? ping(n - 1) : 0;\n}\n\nexport function dup(): void {}\n",
    ),
    (
        "ts/dup.ts",
        "export function dup(): void {}\n\nexport function callsDup(): void {\n  dup();\n}\n",
    ),
    (
        "ts/xoa.ts",
        "/** Xóa tệp khỏi kho lưu trữ. */\nexport function xóaTệp(path: string): void {}\n\n// SECRET_TOKEN=abc123 stays out of symbol answers\nexport function tokenHolder(): string {\n  return \"\";\n}\n\n/** Parses \"quoted\" (FTS) syntax: AND OR NOT * ^ - : NEAR/2 without failing. */\nexport function parseQuery(q: string): string[] {\n  return q.split(\" \");\n}\n",
    ),
    (
        "ts/tsconfig.json",
        "{ \"compilerOptions\": { \"strict\": true, \"target\": \"es2022\" }, \"include\": [\".\"] }\n",
    ),
];

fn ranked(ctx: &NavContext, query: &str, scope: &str) -> (Vec<String>, f64) {
    let p = discover(ctx, query, &opts(DiscoverIn::All, scope))
        .unwrap()
        .packet;
    (
        pluck(at(&p.data, &["symbols"]), "target"),
        at(&p.data, &["symbolTotal"]).as_f64().unwrap(),
    )
}

#[test]
fn discover_ranks_symbols_by_their_words_docs_and_callers() {
    let root = TmpDir::canonical("nav-ranked");
    for (path, text) in SEARCH_FILES {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    let (ws, store) = indexed(root.str());
    let graph = CallGraph::new(&store);
    let ctx = NavContext::new(&store, &ws, &graph);
    let first = |q: &str| ranked(&ctx, q, "").0.first().cloned();
    // doc comments, split identifiers and diacritics, in any language
    for (q, want) in [
        (
            "delete object from bucket",
            "py/storage.py:BlobStore.remove_blob",
        ),
        ("removeBlob", "py/storage.py:BlobStore.remove_blob"),
        ("schedule job with retry", "go/queue.go:Enqueue"),
        ("tinh tong thanh toan", "py/storage.py:tính_tổng"),
        ("xoa tep", "ts/xoa.ts:xóaTệp"),
        ("PDFに変換", "java/Invoice.java:Invoice.renderPdf"),
        (
            "\"quoted\" AND OR NOT * ^ - : NEAR/2",
            "ts/xoa.ts:parseQuery",
        ),
    ] {
        assert_eq!(first(q).as_deref(), Some(want), "{q}");
    }
    // an exact name stays first; of two, the one with a caller ranks first
    assert_eq!(
        ranked(&ctx, "dup", "").0[..2],
        ["ts/dup.ts:dup", "ts/cycle.ts:dup"]
    );
    assert_eq!(
        store.symbols_named("dup", "", 10).unwrap().0[0].id,
        "ts/dup.ts#dup"
    );
    // a cycle ties: by target
    assert_eq!(
        ranked(&ctx, "mutual recursion", "").0,
        ["ts/cycle.ts:ping", "ts/cycle.ts:pong"]
    );
    // the scope applies before the limit, and totals count each symbol once
    assert_eq!(
        ranked(&ctx, "dup", "ts/cycle.ts"),
        (vec!["ts/cycle.ts:dup".to_string()], 1.0)
    );
    let (all, total) = ranked(&ctx, "dup ping", "");
    assert_eq!(total as usize, all.len());
    let mut distinct = all.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), all.len());
    // words without letters or digits match no text, and FTS5 syntax alone is no error
    assert_eq!(ranked(&ctx, "*", "").1, 0.0);
    for q in ["NEAR(\"a\" b", "col:x", "\"", "a*", "^b -c"] {
        assert!(discover(&ctx, q, &opts(DiscoverIn::All, "")).is_ok(), "{q}");
    }
    // comment text ranks a symbol but is never part of a symbol answer
    let p = discover(&ctx, "secret token", &opts(DiscoverIn::Code, ""))
        .unwrap()
        .packet;
    assert_eq!(
        pluck(at(&p.data, &["symbols"]), "target"),
        ["ts/xoa.ts:tokenHolder"]
    );
    assert!(!at(&p.data, &["symbols"]).to_json().contains("abc123"));
    assert!(!render_text(&p, Surface::Cli, None).contains("abc123"));
    // the same query, the same answer
    assert_eq!(
        ranked(&ctx, "mutual recursion dup", ""),
        ranked(&ctx, "mutual recursion dup", "")
    );
}
