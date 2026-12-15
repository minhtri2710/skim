//! Blast radius over a git copy of the app fixture (test/blast.test.ts, library level).

use std::path::{Path, PathBuf};

use super::git::{LineRange, Revision, default_base, parse_diff, rev_parse};
use crate::review::change::{ChangeContext, analyze_change};
use crate::store::Store;
use crate::workspace::Workspace;

fn copy(from: &Path, to: &Path) {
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

struct Repo {
    root: PathBuf,
    base: String,
}

fn sh(root: &Path, args: &[&str]) -> String {
    let o = std::process::Command::new("git")
        .args(["-c", "user.email=t@t", "-c", "user.name=t"])
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn repo(name: &str) -> Repo {
    let root = std::env::temp_dir().join(format!("skim-blast-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/app"),
        &root,
    );
    let root = std::fs::canonicalize(&root).unwrap();
    std::fs::write(root.join(".gitignore"), ".skim/\nnode_modules/\n").unwrap();
    sh(&root, &["init", "-q", "-b", "main"]);
    sh(&root, &["add", "-A"]);
    sh(&root, &["commit", "-q", "-m", "chore: base"]);
    sh(&root, &["checkout", "-q", "-b", "feature"]);
    let base = sh(&root, &["rev-parse", "HEAD"]);
    Repo { root, base }
}

impl Repo {
    fn edit(&self, file: &str, from: &str, to: &str) {
        let p = self.root.join(file);
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains(from), "{from} not in {file}");
        std::fs::write(p, text.replacen(from, to, 1)).unwrap();
    }

    fn reset(&self) {
        sh(&self.root, &["checkout", "-q", "--", "."]);
    }

    fn blast(&self, base: &str) -> Result<crate::blast::blast::BlastReport, String> {
        let root = self.root.to_string_lossy().into_owned();
        let ws: Workspace = crate::workspace::load_workspace(&root)?;
        let store: Store = crate::store::open_database(":memory:").map_err(|e| e.to_string())?;
        crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native)?;
        let ctx = ChangeContext {
            root: &root,
            store: &store,
            workspace: &ws,
        };
        // the caller resolves the base to a commit, as the CLI does: the cache is keyed by the sha
        let sha = rev_parse(&root, base).map_err(|e| e.to_string())?;
        analyze_change(&ctx, &sha, &Revision::Worktree, false)
            .map(|c| c.report)
            .map_err(|e| e.to_string())
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn worktrees(root: &Path) -> usize {
    sh(root, &["worktree", "list"]).lines().count()
}

#[test]
fn blast_classifies_changes_of_the_app_fixture() {
    let r = repo("classify");

    // no change is SAFE and leaves no worktree; the base index is cached
    let report = r.blast("HEAD").unwrap();
    assert_eq!(report.classification.name(), "SAFE");
    assert!(report.symbols.is_empty());
    assert_eq!(worktrees(&r.root), 1);
    assert!(r.root.join(format!(".skim/base-{}.db", r.base)).exists());

    // a comment-only edit is SAFE
    r.edit(
        "src/db.ts",
        "export async function saveOrder",
        "// persists an order\nexport async function saveOrder",
    );
    r.edit(
        "src/domain/pricing.ts",
        "  const net = subtotal(items);",
        "  // net before VAT\n  const net = subtotal(items);",
    );
    let report = r.blast("HEAD").unwrap();
    r.reset();
    assert_eq!(report.classification.name(), "SAFE");
    assert!(report.symbols.is_empty());

    // pricing internals reach POST /orders but break no contract: WATCH
    r.edit(
        "src/domain/pricing.ts",
        "const VAT_RATE = 0.2;",
        "const VAT_RATE = 0.21;",
    );
    let report = r.blast("HEAD").unwrap();
    r.reset();
    assert_eq!(report.classification.name(), "WATCH");
    let vat = report
        .symbols
        .iter()
        .find(|s| s.target == "src/domain/pricing.ts:VAT_RATE")
        .unwrap();
    assert_eq!(
        (vat.change, vat.lines.as_str()),
        ("modified", "src/domain/pricing.ts:9")
    );
    assert_eq!(
        vat.entry_points
            .iter()
            .map(|e| e.detail.as_str())
            .collect::<Vec<_>>(),
        ["http POST /orders"]
    );
    assert_eq!(
        vat.entry_points[0].path,
        [
            "src/routes/orders.ts:callback@9",
            "src/domain/pricing.ts:totalCents",
            "src/domain/pricing.ts:VAT_RATE"
        ]
    );
    assert!(
        report
            .symbols
            .iter()
            .all(|s| s.classification.name() != "BREAKING")
    );

    // an exported signature change with a user in another file is BREAKING
    r.edit(
        "src/db.ts",
        "export async function saveOrder(order: Order): Promise<Order> {",
        "export async function saveOrder(order: Order, tx?: string): Promise<Order> {",
    );
    let report = r.blast("HEAD").unwrap();
    r.reset();
    assert_eq!(
        (
            report.classification.name(),
            report.classification.exit_code()
        ),
        ("BREAKING", 2)
    );
    let save = report
        .symbols
        .iter()
        .find(|s| s.target == "src/db.ts:saveOrder")
        .unwrap();
    assert_eq!(save.classification.name(), "BREAKING");
    assert_eq!(
        save.signature,
        (
            Some("(order: Order) => Promise<Order>".to_string()),
            Some("(order: Order, tx?: string) => Promise<Order>".to_string())
        )
    );
    assert_eq!(
        save.external_dependents,
        ["src/routes/orders.ts:callback@9"]
    );

    // an interface used only as a type in another file is BREAKING
    r.edit(
        "src/domain/pricing.ts",
        "  quantity: number;",
        "  quantity: number;\n  discount: number;",
    );
    let report = r.blast("HEAD").unwrap();
    r.reset();
    let item = report
        .symbols
        .iter()
        .find(|s| s.target == "src/domain/pricing.ts:LineItem")
        .unwrap();
    assert_eq!(item.classification.name(), "BREAKING");
    assert_eq!(
        item.external_dependents,
        ["src/routes/orders.ts:callback@9"]
    );

    // the default base is the merge-base with main; an unknown revision fails and leaves no worktree
    assert_eq!(default_base(&r.root.to_string_lossy()).unwrap(), r.base);
    assert_eq!(
        rev_parse(&r.root.to_string_lossy(), "HEAD").unwrap(),
        r.base
    );
    let err = rev_parse(&r.root.to_string_lossy(), "nope").unwrap_err();
    assert_eq!(err.to_string(), "unknown git revision \"nope\"");
    assert_eq!(worktrees(&r.root), 1);
    let leftovers: Vec<_> = std::fs::read_dir(r.root.join(".skim"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".partial"))
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn hunks_map_to_old_and_new_line_ranges() {
    let text = [
        "diff --git a/app/src/a.ts b/app/src/a.ts",
        "--- a/app/src/a.ts",
        "+++ b/app/src/a.ts",
        "@@ -3 +3,2 @@ x",
        "@@ -10,2 +11,0 @@ y",
        "diff --git a/app/src/new.ts b/app/src/new.ts",
        "--- /dev/null",
        "+++ b/app/src/new.ts",
        "@@ -0,0 +1,4 @@",
        "diff --git a/other/x.ts b/other/x.ts",
        "--- a/other/x.ts",
        "+++ b/other/x.ts",
        "@@ -1 +1 @@",
    ]
    .join("\n");
    let to_logical = |p: &str| p.strip_prefix("app/").map(String::from);
    let got = parse_diff(&text, &to_logical);
    assert_eq!(got.len(), 2);
    let r = |s: i64, e: i64| LineRange { start: s, end: e };
    assert_eq!(
        (got[0].old_path.as_deref(), got[0].new_path.as_deref()),
        (Some("src/a.ts"), Some("src/a.ts"))
    );
    assert_eq!(got[0].old_ranges, [r(3, 3), r(10, 11)]);
    assert_eq!(got[0].new_ranges, [r(3, 4), r(11, 11)]);
    assert_eq!(
        (got[1].old_path.clone(), got[1].new_path.as_deref()),
        (None, Some("src/new.ts"))
    );
    assert!(got[1].old_ranges.is_empty());
    assert_eq!(got[1].new_ranges, [r(1, 4)]);
}

#[test]
fn committed_heads_and_removed_entry_points() {
    let r = repo("route");
    r.edit(
        "src/routes/webhooks.ts",
        "webhooksRouter.post(\"/webhooks/stripe/refunds\", handleRefund);",
        "",
    );
    sh(&r.root, &["commit", "-qam", "fix: drop refunds"]);
    let head = sh(&r.root, &["rev-parse", "HEAD"]);
    let root = r.root.to_string_lossy().into_owned();
    let ws = crate::workspace::load_workspace(&root).unwrap();
    let store = crate::store::open_database(":memory:").unwrap();
    crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native).unwrap();
    let ctx = ChangeContext {
        root: &root,
        store: &store,
        workspace: &ws,
    };
    let report = analyze_change(&ctx, "main", &Revision::Commit(head), false)
        .unwrap()
        .report;
    assert_eq!(report.classification.exit_code(), 2);
    assert_eq!(report.entry_points.len(), 1);
    let e = &report.entry_points[0];
    assert_eq!(
        (
            e.classification.name(),
            e.change,
            e.kind.as_str(),
            e.detail.as_str(),
            e.target.as_str()
        ),
        (
            "BREAKING",
            "removed",
            "webhook",
            "POST /webhooks/stripe/refunds",
            "src/routes/webhooks.ts:handleRefund"
        )
    );
}
