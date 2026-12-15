//! Finding diff and architecture drift (test/review.test.ts, library level).

use std::path::{Path, PathBuf};

use super::change::{ChangeContext, analyze_change, diff_findings};
use super::drift::architecture_drift;
use crate::blast::git::{Revision, rev_parse};
use crate::js::Value;
use crate::model::{FindingFact, Location};

fn finding(id: &str, line: i64, message: &str) -> FindingFact {
    FindingFact {
        id: id.into(),
        rule_id: "idempotency".into(),
        severity: "error".into(),
        message: message.into(),
        location: Location {
            file: "a.ts".into(),
            start_line: line,
            end_line: line,
        },
        evidence: Value::Object(Default::default()),
    }
}

#[test]
fn a_finding_that_only_moved_lines_is_neither_introduced_nor_resolved() {
    let d = diff_findings(
        &[finding("a", 3, "m"), finding("b", 9, "other")],
        &[finding("a2", 5, "m"), finding("c", 12, "new")],
    );
    assert_eq!(d.introduced, [finding("c", 12, "new")]);
    assert_eq!(d.resolved, [finding("b", 9, "other")]);
    assert_eq!(d.moved, 1);
}

fn sh(cwd: &Path, args: &[&str]) -> String {
    let o = std::process::Command::new("git")
        .args(["-c", "user.email=t@t", "-c", "user.name=t"])
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn put(root: &Path, file: &str, text: &str) {
    let p = root.join(file);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("skim-drift-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::canonicalize(&d).unwrap()
}

/// The drift of the working tree against HEAD.
fn drift_of(root: &Path) -> crate::review::drift::ArchitectureDrift {
    let r = root.to_string_lossy().into_owned();
    let (ws, store) = crate::nav::nav_tests::indexed(&r);
    let ctx = ChangeContext {
        root: &r,
        store: &store,
        workspace: &ws,
    };
    let base = rev_parse(&r, "HEAD").unwrap();
    analyze_change(&ctx, &base, &Revision::Worktree, true)
        .unwrap()
        .drift
        .unwrap()
}

#[test]
fn drift_is_advice_cross_service_import_importers_and_co_change() {
    let dir = tmp("repo");
    let repo = dir.join("repo");
    put(&repo, ".gitignore", ".skim/\n");
    put(&repo, "package.json", "{ \"name\": \"mono\" }");
    put(&repo, "orders/package.json", "{ \"name\": \"orders\" }");
    put(&repo, "billing/package.json", "{ \"name\": \"billing\" }");
    put(&repo, "billing/rates.ts", "export const rate = 1;\n");
    put(&repo, "orders/notes.ts", "export const note = 0;\n");
    sh(&repo, &["init", "-q", "-b", "main"]);
    // orders/order.ts and orders/schema.ts change together in each of three commits
    for i in 0..3 {
        put(
            &repo,
            "orders/order.ts",
            &format!("import {{ v }} from \"./schema\";\nexport const order = () => v + {i};\n"),
        );
        put(
            &repo,
            "orders/schema.ts",
            &format!("export const v = {i};\n"),
        );
        sh(&repo, &["add", "-A"]);
        sh(
            &repo,
            &["commit", "-q", "-m", &format!("chore: orders {i}")],
        );
    }

    put(
        &repo,
        "orders/order.ts",
        "import { v } from \"./schema\";\nimport { rate } from \"../billing/rates\";\nexport const order = () => v * rate;\n",
    );
    let d = drift_of(&repo);
    assert_eq!(d.service_dependencies.len(), 1);
    let s = &d.service_dependencies[0];
    assert_eq!(
        (
            s.from.as_str(),
            s.to.as_str(),
            s.change,
            s.imports,
            s.example.as_str()
        ),
        (
            "orders",
            "billing",
            "added",
            1,
            "orders/order.ts:2 -> billing/rates.ts"
        )
    );
    assert_eq!(d.hotspots.len(), 1);
    assert_eq!(
        (
            d.hotspots[0].file.as_str(),
            d.hotspots[0].dependents_before,
            d.hotspots[0].dependents_after
        ),
        ("billing/rates.ts", 0, 1)
    );
    assert_eq!(d.co_change.len(), 1);
    let c = &d.co_change[0];
    assert_eq!(
        (c.file.as_str(), c.partner.as_str(), c.shared, c.of),
        ("orders/order.ts", "orders/schema.ts", 3, 3)
    );
    assert!(d.limits.is_empty());
    sh(&repo, &["checkout", "-q", "--", "orders/order.ts"]);

    // an unrelated change has no drift
    put(&repo, "orders/notes.ts", "export const note = 1;\n");
    let d = drift_of(&repo);
    assert!(
        d.service_dependencies.is_empty()
            && d.hotspots.is_empty()
            && d.concentration.is_empty()
            && d.co_change.is_empty()
            && d.limits.is_empty()
    );
    sh(&repo, &["checkout", "-q", "--", "orders/notes.ts"]);

    // a shallow clone says its history is cut short
    let shallow = dir.join("shallow");
    sh(
        &dir,
        &[
            "clone",
            "-q",
            "--depth",
            "1",
            &format!("file://{}", repo.display()),
            shallow.to_str().unwrap(),
        ],
    );
    put(
        &shallow,
        "orders/order.ts",
        "import { v } from \"./schema\";\nexport const order = () => v * 2;\n",
    );
    let d = drift_of(&shallow);
    assert!(d.co_change.is_empty());
    assert_eq!(
        d.limits,
        ["co-change: the clone is shallow, so the history is cut short"]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_crossing_a_threshold_is_a_concentration_point_and_metrics_are_deterministic() {
    let dir = tmp("conc");
    let tree = |name: &str, importers: usize, effects: bool| {
        let root = dir.join(name);
        put(
            &root,
            "package.json",
            "{ \"name\": \"x\", \"dependencies\": { \"pg\": \"8\" } }",
        );
        put(
            &root,
            "src/hub.ts",
            if effects {
                "import { readFileSync, writeFileSync } from \"node:fs\";\nexport const hub = (p: string) => { writeFileSync(p, readFileSync(p)); return fetch(p); };\n"
            } else {
                "export const hub = 1;\n"
            },
        );
        for i in 0..importers {
            put(
                &root,
                &format!("src/use{i:02}.ts"),
                "import { hub } from \"./hub\";\nexport const u = hub;\n",
            );
        }
        root.to_string_lossy().into_owned()
    };
    let (_w1, before) = crate::nav::nav_tests::indexed(&tree("before", 14, false));
    let (_w2, after) = crate::nav::nav_tests::indexed(&tree("after", 15, true));
    let changed = vec!["src/hub.ts".to_string()];
    let d = architecture_drift(&before, &after, &changed, None).unwrap();
    assert_eq!(d.concentration.len(), 1);
    assert_eq!(d.concentration[0].file, "src/hub.ts");
    assert_eq!(
        d.concentration[0].reasons,
        ["importers 14 -> 15", "kinds of side effect 0 -> 3"]
    );
    assert_eq!(d.hotspots.len(), 1);
    assert_eq!(
        (
            d.hotspots[0].file.as_str(),
            d.hotspots[0].dependents_before,
            d.hotspots[0].dependents_after
        ),
        ("src/hub.ts", 14, 15)
    );
    assert_eq!(
        architecture_drift(&before, &after, &changed, None)
            .unwrap()
            .to_js(),
        d.to_js()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
