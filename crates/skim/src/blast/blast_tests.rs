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
        "new file mode 100644",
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
fn hunk_lines_keep_their_text_and_numbers_and_header_lookalikes_stay_content() {
    let text = [
        "diff --git a/src/a.ts b/src/a.ts",
        "index 1111111..2222222 100644",
        "--- a/src/a.ts",
        "+++ b/src/a.ts",
        "@@ -2,1 +2,2 @@ x",
        "--- a/src/evil.ts",
        "+++ b/src/evil.ts",
        "+new file mode 100644",
        "\\ No newline at end of file",
        "diff --git a/src/link.ts b/src/link.ts",
        "new file mode 120000",
        "--- /dev/null",
        "+++ b/src/link.ts",
        "@@ -0,0 +1 @@",
        "+../../secret.ts",
    ]
    .join("\n");
    let got = parse_diff(&text, &|p: &str| Some(p.to_string()));
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].removed, [(2, "-- a/src/evil.ts".to_string())]);
    assert_eq!(
        got[0].added,
        [
            (2, "++ b/src/evil.ts".to_string()),
            (3, "new file mode 100644".to_string())
        ]
    );
    assert!(got[0].old_path.is_some(), "a content line is not a marker");
    assert!(
        got[1].added.is_empty() && got[1].new_ranges == [LineRange { start: 1, end: 1 }],
        "a symbolic link's target is a path, not text"
    );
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

#[test]
fn real_git_diffs_map_to_logical_paths_whatever_the_display_settings() {
    use super::git::{diff, path_map};
    let dir = crate::tmpdir::TmpDir::new("blast-diff-paths");
    let root = std::fs::canonicalize(&*dir).unwrap();
    sh(&root, &["init", "-q", "-b", "main"]);
    // display settings that change the header and quoting of a diff
    sh(&root, &["config", "diff.noprefix", "true"]);
    sh(&root, &["config", "diff.mnemonicPrefix", "true"]);
    sh(&root, &["config", "core.quotepath", "true"]);
    let names = [
        "plain.ts",
        "with space.ts",
        "quo\"te.ts",
        "uni\u{e9}\u{4e2d}.ts",
        "a b/b c.ts",
        "b/ b/x.ts",
        "gone.ts",
        "old.ts",
        "bin.ts",
        "mode.ts",
    ];
    let write = |name: &str, text: &[u8]| {
        let p = root.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    for n in names {
        write(n, b"one\ntwo\nthree\n");
    }
    write("bin.ts", b"\0\x01binary\n");
    write("outside.txt", b"x\n");
    sh(&root, &["add", "-A"]);
    sh(&root, &["commit", "-q", "-m", "base"]);
    let base = sh(&root, &["rev-parse", "HEAD"]);
    for n in [
        "plain.ts",
        "with space.ts",
        "quo\"te.ts",
        "uni\u{e9}\u{4e2d}.ts",
        "a b/b c.ts",
        "b/ b/x.ts",
    ] {
        // content imitating headers must not move the changed lines
        write(
            n,
            b"one\nTWO\n--- a/other.ts\n+++ b/other.ts\ndiff --git a/x b/x\nthree\n",
        );
    }
    std::fs::remove_file(root.join("gone.ts")).unwrap();
    write("bin.ts", b"\0\x02other\n");
    write("outside.txt", b"y\n");
    write("fresh.ts", b"new\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.join("mode.ts"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }
    std::fs::write(root.join(".gitignore"), ".skim/\n").unwrap();
    sh(&root, &["add", "-A"]);
    sh(&root, &["config", "core.fileMode", "true"]);
    let repo_root = root.to_string_lossy().into_owned();
    let ws = crate::workspace::load_workspace(&repo_root).unwrap();
    let repo = crate::git::repo_of(&repo_root).unwrap();
    let paths = path_map(&ws, &repo);
    let r = |s: i64, e: i64| LineRange { start: s, end: e };
    for head in [Revision::Staged, Revision::Worktree] {
        let got = diff(&repo, &paths, &base, &head).unwrap();
        let by = |p: &str| {
            got.iter()
                .find(|d| d.new_path.as_deref().or(d.old_path.as_deref()) == Some(p))
        };
        for n in [
            "plain.ts",
            "with space.ts",
            "quo\"te.ts",
            "uni\u{e9}\u{4e2d}.ts",
            "a b/b c.ts",
            "b/ b/x.ts",
        ] {
            let d = by(n).unwrap_or_else(|| panic!("{n} missing from {got:?}"));
            assert_eq!(d.old_ranges, [r(2, 2)], "{n}");
            assert_eq!(d.new_ranges, [r(2, 5)], "{n}");
            assert_eq!(
                (d.old_path.as_deref(), d.new_path.as_deref()),
                (Some(n), Some(n))
            );
        }
        let gone = by("gone.ts").unwrap();
        assert_eq!(
            (gone.old_path.as_deref(), gone.new_path.as_deref()),
            (Some("gone.ts"), None)
        );
        assert_eq!(gone.old_ranges, [r(1, 3)]);
        let fresh = by("fresh.ts").unwrap();
        assert_eq!(
            (fresh.old_path.as_deref(), fresh.new_path.as_deref()),
            (None, Some("fresh.ts"))
        );
        // binary and mode-only changes keep their path but never invent a range
        for n in ["bin.ts", "mode.ts"] {
            let d = by(n).unwrap_or_else(|| panic!("{n} missing"));
            assert!(
                d.old_ranges.is_empty() && d.new_ranges.is_empty(),
                "{n}: {d:?}"
            );
        }
        assert!(by("old.ts").is_none());
    }
    sh(&root, &["commit", "-q", "-m", "head"]);
    let head = rev_parse(&repo_root, "HEAD").unwrap();
    let got = diff(&repo, &paths, &base, &Revision::Commit(head)).unwrap();
    assert!(
        got.iter()
            .any(|d| d.new_path.as_deref() == Some("with space.ts"))
    );
}

#[test]
fn pure_deletions_and_project_filtering_in_parsed_diffs() {
    let text = [
        "diff --git a/app/s p.ts b/app/s p.ts",
        "index 1..2 100644",
        "--- a/app/s p.ts",
        "+++ b/app/s p.ts",
        "@@ -4,2 +3,0 @@",
        "diff --git a/lib/x.ts b/lib/x.ts",
        "@@ -1 +1 @@",
        "diff --git \"a/app/q\\\"\\303\\251.ts\" \"b/app/q\\\"\\303\\251.ts\"",
        "@@ -1 +1 @@",
        "diff --git a/app/mismatch.ts b/app/other.ts",
        "@@ -1 +1 @@",
    ]
    .join("\n");
    let got = parse_diff(&text, &|p: &str| p.strip_prefix("app/").map(String::from));
    let names: Vec<_> = got.iter().map(|d| d.new_path.clone().unwrap()).collect();
    assert_eq!(names, ["s p.ts", "q\"\u{e9}.ts"]);
    let r = |s: i64, e: i64| LineRange { start: s, end: e };
    assert_eq!(got[0].old_ranges, [r(4, 5)]);
    assert_eq!(got[0].new_ranges, [r(3, 3)]);
}

// ---- revision lifecycle (index_revision) ----

use super::git::index_revision;
use crate::store::open_readonly;

struct Rev {
    ws: Workspace,
    git: crate::git::Repo,
}

fn rev_of(r: &Repo) -> Rev {
    let root = r.root.to_string_lossy().into_owned();
    Rev {
        ws: crate::workspace::load_workspace(&root).unwrap(),
        git: crate::git::repo_of(&root).unwrap(),
    }
}

impl Rev {
    fn index(&self, rev: &Revision, name: &str, findings: bool) -> Result<Store, String> {
        index_revision(&self.ws, &self.git, rev, name, findings, None)
    }
}

fn db_of(r: &Repo, name: &str, key: &str) -> PathBuf {
    r.root.join(format!(".skim/{name}-{key}.db"))
}

fn meta(path: &Path, key: &str) -> Option<String> {
    open_readonly(&path.to_string_lossy())
        .unwrap()
        .unwrap()
        .meta(key)
        .unwrap()
}

/// Partial builds in .skim and scratch directories of this repository's revision builds (named by a hash of the
/// cache path, so builds of other tests running beside are not counted).
fn leftovers(r: &Repo) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(r.root.join(".skim"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".partial") || n.ends_with(".tmp"))
        .collect();
    let mine: Vec<String> = ["base", "head"]
        .iter()
        .flat_map(|name| {
            std::fs::read_dir(r.root.join(".skim"))
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(move |n| n.starts_with(&format!("{name}-")) && n.ends_with(".db"))
        })
        .map(|n| r.root.join(".skim").join(n).to_string_lossy().into_owned())
        .collect();
    let prefixes: Vec<String> = mine
        .iter()
        .map(|p| format!("skim-revision-{}-", &skim_core::model::sha256(p)[..8]))
        .collect();
    out.extend(
        std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| prefixes.iter().any(|p| n.starts_with(p.as_str()))),
    );
    out.sort();
    out
}

fn mtime(p: &Path) -> std::time::SystemTime {
    std::fs::metadata(p).unwrap().modified().unwrap()
}

/// An index-only use leaves no findings; the next use that needs them (review, CI, check --new-since) gets them
/// complete, from the same revision, and an index-only use after that reuses the complete file.
#[test]
fn blast_then_review_gets_complete_findings_and_the_reverse_reuses_them() {
    let r = repo("lifecycle-order");
    let v = rev_of(&r);
    let base = Revision::Commit(r.base.clone());
    let path = db_of(&r, "base", &r.base);

    v.index(&base, "base", false).unwrap();
    assert_eq!(meta(&path, "findings").as_deref(), Some("none"));
    assert!(
        v.index(&base, "base", false)
            .unwrap()
            .list_findings()
            .unwrap()
            .is_empty(),
        "a blast-only index ran the rules"
    );

    let full = v.index(&base, "base", true).unwrap();
    assert_eq!(meta(&path, "findings").as_deref(), Some("complete"));
    assert!(
        !full.list_findings().unwrap().is_empty(),
        "the fixture has findings at its base"
    );
    let fresh_findings = {
        let again = repo("lifecycle-order-fresh");
        let w = rev_of(&again);
        w.index(&Revision::Commit(again.base.clone()), "base", true)
            .unwrap()
            .list_findings()
            .unwrap()
    };
    assert_eq!(
        full.list_findings().unwrap(),
        fresh_findings,
        "findings after index-only use equal a fresh run"
    );

    let stamp = mtime(&path);
    std::thread::sleep(std::time::Duration::from_millis(50));
    v.index(&base, "base", false).unwrap();
    v.index(&base, "base", true).unwrap();
    assert_eq!(meta(&path, "findings").as_deref(), Some("complete"));
    assert!(
        mtime(&path) >= stamp,
        "the complete index was rebuilt instead of reused"
    );
    assert_eq!(leftovers(&r), Vec::<String>::new());
}

/// A cached index made by other inputs (another analyzer build, other installed packages) or against another OSV
/// cache is not served.
#[test]
fn a_cached_revision_is_rebuilt_when_its_inputs_changed() {
    let r = repo("lifecycle-inputs");
    let v = rev_of(&r);
    let base = Revision::Commit(r.base.clone());
    let path = db_of(&r, "base", &r.base);
    v.index(&base, "base", true).unwrap();
    let inputs = meta(&path, "inputs").unwrap();
    let osv = meta(&path, "osv").unwrap();

    let set = |key: &str, value: &str| {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute("UPDATE meta SET value = ?1 WHERE key = ?2", [value, key])
            .unwrap();
    };
    set("inputs", "another analyzer");
    v.index(&base, "base", false).unwrap();
    assert_eq!(
        meta(&path, "inputs").unwrap(),
        inputs,
        "an index of another analyzer was served"
    );

    std::fs::create_dir_all(r.root.join(".skim/osv/queries")).unwrap();
    std::fs::write(r.root.join(".skim/osv/queries/q.json"), "{}\n").unwrap();
    v.index(&base, "base", true).unwrap();
    assert_ne!(
        meta(&path, "osv").unwrap(),
        osv,
        "findings were served against an older OSV cache"
    );
    // index-only use does not depend on the OSV cache
    let stamp = meta(&path, "osv");
    std::fs::write(r.root.join(".skim/osv/queries/q2.json"), "{}\n").unwrap();
    v.index(&base, "base", false).unwrap();
    assert_eq!(meta(&path, "osv"), stamp);
    assert_eq!(leftovers(&r), Vec::<String>::new());
}

/// The staged revision is exactly the git index: later edits of the working tree and of the index change the key, and
/// what is analyzed is what that key lists.
#[test]
fn a_staged_revision_is_the_listing_it_is_keyed_by() {
    let r = repo("lifecycle-staged");
    let v = rev_of(&r);
    r.edit(
        "src/domain/pricing.ts",
        "const VAT_RATE = 0.2;",
        "const VAT_RATE = 0.21;",
    );
    sh(&r.root, &["add", "src/domain/pricing.ts"]);
    let first = v.index(&Revision::Staged, "head", false).unwrap();
    let rate = |s: &Store| {
        s.list_symbols(Some("src/domain/pricing.ts"))
            .unwrap()
            .into_iter()
            .find(|x| x.name == "VAT_RATE")
            .unwrap()
            .signature
    };
    assert!(rate(&first).contains("0.21"), "{}", rate(&first));

    // an unstaged edit on top does not reach the staged revision, and does not change its key
    r.edit(
        "src/domain/pricing.ts",
        "const VAT_RATE = 0.21;",
        "const VAT_RATE = 0.99;",
    );
    let heads = |r: &Repo| -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(r.root.join(".skim"))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("head-"))
            .collect();
        v.sort();
        v
    };
    let before = heads(&r);
    let again = v.index(&Revision::Staged, "head", false).unwrap();
    assert!(rate(&again).contains("0.21"), "{}", rate(&again));
    assert_eq!(heads(&r), before);

    // staging the new content is another revision
    sh(&r.root, &["add", "src/domain/pricing.ts"]);
    let second = v.index(&Revision::Staged, "head", false).unwrap();
    assert!(rate(&second).contains("0.99"), "{}", rate(&second));
    assert_eq!(heads(&r).len(), before.len() + 1);
    assert_eq!(worktrees(&r.root), 1);
    assert_eq!(leftovers(&r), Vec::<String>::new());
}

/// Callers racing on one key each get a complete index; one file is published and nothing is left behind.
#[test]
fn concurrent_builders_of_one_revision_publish_one_complete_file() {
    let r = repo("lifecycle-race");
    let results: Vec<Result<usize, String>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    let v = rev_of(&r);
                    v.index(&Revision::Commit(r.base.clone()), "base", true)
                        .map(|s| s.list_symbols(None).unwrap().len())
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let counts: Vec<usize> = results.into_iter().map(|x| x.unwrap()).collect();
    assert!(
        counts.iter().all(|c| *c == counts[0] && *c > 0),
        "{counts:?}"
    );
    let published: Vec<_> = std::fs::read_dir(r.root.join(".skim"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("base-"))
        .collect();
    assert_eq!(published.len(), 1);
    assert_eq!(
        meta(&published[0].path(), "findings").as_deref(),
        Some("complete")
    );
    assert_eq!(worktrees(&r.root), 1);
    assert_eq!(leftovers(&r), Vec::<String>::new());
}

/// A failed build removes what it created and nothing else: not another process's worktree or partial file.
#[test]
fn a_failed_revision_build_cleans_only_its_own_files() {
    let r = repo("lifecycle-failure");
    let v = rev_of(&r);
    // someone else's linked worktree and partial build, which a repository-wide prune or sweep would remove
    let other = std::env::temp_dir().join(format!("skim-other-wt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&other);
    sh(
        &r.root,
        &[
            "worktree",
            "add",
            "--detach",
            "-q",
            &other.to_string_lossy(),
            "HEAD",
        ],
    );
    std::fs::remove_dir_all(&other).unwrap(); // prunable: a `git worktree prune` would drop its record
    std::fs::create_dir_all(r.root.join(".skim")).unwrap();
    let foreign = r
        .root
        .join(".skim/base-0000000000000000000000000000000000000000.db.4242-0.partial");
    std::fs::write(&foreign, "x").unwrap();
    let listed = sh(&r.root, &["worktree", "list", "--porcelain"]);

    let missing = "0123456789012345678901234567890123456789";
    let err = v
        .index(&Revision::Commit(missing.into()), "base", true)
        .err()
        .expect("a missing commit cannot be indexed");
    assert!(!err.is_empty());
    assert_eq!(
        sh(&r.root, &["worktree", "list", "--porcelain"]),
        listed,
        "worktree records changed"
    );
    assert!(foreign.exists(), "another build's partial file was removed");
    assert!(!db_of(&r, "base", missing).exists());
    assert_eq!(
        leftovers(&r),
        vec!["base-0000000000000000000000000000000000000000.db.4242-0.partial".to_string()]
    );
    sh(&r.root, &["worktree", "prune"]);
}

/// The names of a file are read once per revision, however many symbols ask for them.
#[test]
fn a_table_of_names_is_built_once_per_file_and_revision() {
    let r = repo("tables");
    let many: String = (0..1000)
        .map(|i| format!("export function f{i}(a: number): number {{\n  return a + {i};\n}}\n"))
        .collect();
    std::fs::write(r.root.join("src/many.ts"), &many).unwrap();
    sh(&r.root, &["add", "-A"]);
    sh(&r.root, &["commit", "-q", "-m", "feat: many"]);
    r.edit("src/many.ts", "a + 500;", "a + 5000;");
    super::names::BUILT.with(|b| b.borrow_mut().clear());
    let report = r.blast("HEAD").unwrap();
    assert_eq!(report.symbols.len(), 1);
    let built = super::names::BUILT.with(|b| b.borrow().clone());
    assert_eq!(built, ["src/many.ts", "src/many.ts"]);
}

/// Files a barrel names and the change leaves alone are read in the head only.
#[test]
fn unchanged_files_behind_a_star_are_not_read_at_base() {
    stars_read_once("stars", "", "export * from \"./m1\";\n");
}

/// The same when a name goes that the barrel passed on beside its stars.
#[test]
fn unchanged_files_behind_a_star_are_not_read_at_base_for_a_name() {
    let named = "export { k } from \"../k\";\n";
    stars_read_once("stars-named", named, named);
}

fn stars_read_once(label: &str, more: &str, gone: &str) {
    let r = repo(label);
    std::fs::write(r.root.join("src/k.ts"), "export const k = 1;\n").unwrap();
    std::fs::create_dir_all(r.root.join("src/stars")).unwrap();
    let mut barrel = String::new();
    for i in 0..12 {
        std::fs::write(
            r.root.join(format!("src/stars/m{i}.ts")),
            format!("export const v{i} = {i};\n"),
        )
        .unwrap();
        barrel.push_str(&format!("export * from \"./m{i}\";\n"));
    }
    barrel.push_str(more);
    std::fs::write(r.root.join("src/stars/index.ts"), &barrel).unwrap();
    sh(&r.root, &["add", "-A"]);
    sh(&r.root, &["commit", "-q", "-m", "feat: stars"]);
    r.edit("src/stars/index.ts", gone, "");
    super::names::BUILT.with(|b| b.borrow_mut().clear());
    let report = r.blast("HEAD").unwrap();
    assert!(!report.lost.unknown.is_empty() || !report.lost.reexports.is_empty());
    let built = super::names::BUILT.with(|b| b.borrow().clone());
    for i in (0..12).filter(|i| *i != 1) {
        let name = format!("src/stars/m{i}.ts");
        assert_eq!(
            built.iter().filter(|f| **f == name).count(),
            1,
            "{name}: {built:?}"
        );
    }
}
