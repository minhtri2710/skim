//! Reproducing a static finding later: a fingerprint holds hashes, never source or secret values; verification
//! tells reproduced from different, gone and inconclusive, and names what drifted (revision, config, sources). A
//! corrupted, cut, oversized or foreign artifact is refused.

mod support;

use std::path::Path;

use serde_json::Value;
use support::{Fixture, skim, write_file};

fn json(root: &Path, args: &[&str]) -> (i32, Value) {
    let mut all = args.to_vec();
    all.push("--json");
    let r = skim(root, &all);
    let v = serde_json::from_str(&r.stdout)
        .unwrap_or_else(|_| panic!("{args:?}: {} {}", r.stdout, r.stderr));
    (r.code, v)
}

fn finding(root: &Path, rule: &str) -> String {
    let (_, v) = json(root, &["check"]);
    v["data"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["ruleId"] == rule)
        .unwrap_or_else(|| panic!("no {rule}: {v}"))["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn verify(root: &Path, file: &Path) -> (i32, String, Vec<String>) {
    let (code, v) = json(root, &["reproduce", "--verify", file.to_str().unwrap()]);
    let drift = v["data"]["drift"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d.as_str().unwrap().to_string())
        .collect();
    (
        code,
        v["data"]["verdict"].as_str().unwrap().to_string(),
        drift,
    )
}

fn record(root: &Path, id: &str, out: &Path) {
    let r = skim(
        root,
        &["reproduce", &id[..8], "--out", out.to_str().unwrap()],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
}

#[test]
fn a_finding_is_reproduced_until_its_source_changes_and_drift_is_named() {
    let fx = Fixture::new("app");
    fx.commit_all();
    let cycle = finding(&fx.root, "no-circular");
    let fp = fx.root.join("cycle.finding");
    record(&fx.root, &cycle, &fp);
    let text = std::fs::read_to_string(&fp).unwrap();
    // the cycle's evidence names both files: both are fingerprinted
    assert!(
        text.contains(" src/util/format.ts\t") && text.contains(" src/util/money.ts\n"),
        "{text}"
    );
    assert_eq!(verify(&fx.root, &fp), (0, "reproduced".into(), vec![]));
    // a file the finding does not rest on changes nothing it reports
    write_file(
        &fx.root,
        "src/ui/view.ts",
        &format!(
            "{}// note\n",
            std::fs::read_to_string(fx.root.join("src/ui/view.ts")).unwrap()
        ),
    );
    assert_eq!(verify(&fx.root, &fp), (0, "reproduced".into(), vec![]));
    // a commit, a rules edit and an edit of one file of the cycle that keeps it: reproduced, with that drift
    fx.git(&["add", "-A"]);
    fx.git(&["commit", "-q", "-m", "chore: note"]);
    let money = std::fs::read_to_string(fx.root.join("src/util/money.ts")).unwrap();
    write_file(&fx.root, "src/util/money.ts", &format!("{money}// kept\n"));
    let rules = std::fs::read_to_string(fx.root.join(".skim-rules.yaml")).unwrap();
    write_file(&fx.root, ".skim-rules.yaml", &format!("{rules}# edited\n"));
    let (code, verdict, drift) = verify(&fx.root, &fp);
    assert_eq!((code, verdict.as_str()), (0, "reproduced"));
    assert_eq!(drift.len(), 3, "{drift:?}");
    assert!(drift[0].starts_with("revision "), "{drift:?}");
    assert_eq!(
        drift[1],
        "config: .skim-rules.yaml or skim.workspace.yaml changed"
    );
    assert_eq!(drift[2], "source src/util/money.ts changed");
    // breaking the cycle: the finding is gone (exit 1)
    write_file(
        &fx.root,
        "src/util/money.ts",
        "export const cents = (n: number) => n * 100;\n",
    );
    let (code, verdict, drift) = verify(&fx.root, &fp);
    assert_eq!((code, verdict.as_str()), (1, "gone"));
    assert!(
        drift.contains(&"source src/util/money.ts changed".to_string()),
        "{drift:?}"
    );
}

#[test]
fn another_finding_at_the_same_place_is_different_and_an_unanalyzed_file_is_inconclusive() {
    let fx = Fixture::new("app");
    fx.commit_all();
    let id = finding(&fx.root, "idempotency");
    let fp = fx.root.join("webhook.finding");
    let r = skim(
        &fx.root,
        &["reproduce", &id[..8], "--out", fp.to_str().unwrap()],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    // the same write moved two lines down: one finding of the rule in the file, not the one recorded
    let path = fx.root.join("src/routes/webhooks.ts");
    let text = std::fs::read_to_string(&path).unwrap();
    let moved = text.replacen("  const payment", "  // a\n  // b\n  const payment", 1);
    assert_ne!(text, moved);
    std::fs::write(&path, &moved).unwrap();
    let (code, verdict, _) = verify(&fx.root, &fp);
    assert_eq!((code, verdict.as_str()), (1, "different"));
    // the same write at the same line, with another statement in its slice: the same finding, other evidence
    let reworded = text.replacen(
        "amountCents: event.data.amount }",
        "amountCents: event.data.amount, note: 1 }",
        1,
    );
    assert_ne!(text, reworded);
    std::fs::write(&path, &reworded).unwrap();
    let (code, v) = json(&fx.root, &["reproduce", "--verify", fp.to_str().unwrap()]);
    assert_eq!(
        (code, v["data"]["verdict"].as_str()),
        (1, Some("different"))
    );
    assert_eq!(v["data"]["reason"], "the same finding, with other evidence");
    // the file excluded from analysis: its absence proves nothing
    std::fs::write(&path, &text).unwrap();
    write_file(
        &fx.root,
        ".skim-rules.yaml",
        &format!(
            "{}exclude: ['^src/routes/']\n",
            std::fs::read_to_string(fx.root.join(".skim-rules.yaml")).unwrap()
        ),
    );
    let (code, verdict, _) = verify(&fx.root, &fp);
    assert_eq!((code, verdict.as_str()), (1, "inconclusive"));
}

#[test]
fn a_file_the_evidence_names_by_target_is_fingerprinted_and_its_edit_is_drift() {
    let fx = Fixture::new("app");
    write_file(
        &fx.root,
        "src/routes/refunds.ts",
        "import { Router, type Request, type Response } from \"express\";\nimport { saveRefund } from \"../refundStore\";\n\nexport const refundsRouter = Router();\n\nrefundsRouter.post(\"/webhooks/refund\", async (req: Request, res: Response) => {\n  await saveRefund(req.body.id);\n  return res.status(200).send();\n});\n",
    );
    write_file(
        &fx.root,
        "src/refundStore.ts",
        "import { prisma } from \"./db\";\n\nexport async function saveRefund(id: string): Promise<void> {\n  await prisma.payment.create({ data: { id, eventId: id, amountCents: 0 } });\n}\n",
    );
    fx.commit_all();
    let (_, v) = json(&fx.root, &["check"]);
    let f = v["data"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| {
            f["ruleId"] == "idempotency"
                && f["message"].as_str().unwrap().contains("/webhooks/refund")
        })
        .unwrap_or_else(|| panic!("{v}"))
        .clone();
    let fp = fx.root.join("refund.finding");
    record(&fx.root, f["id"].as_str().unwrap(), &fp);
    let text = std::fs::read_to_string(&fp).unwrap();
    assert!(
        text.contains(" src/refundStore.ts") && text.contains(" src/routes/refunds.ts"),
        "{text}"
    );
    let file = f["location"]["file"].as_str().unwrap();
    let other = if file == "src/refundStore.ts" {
        "src/routes/refunds.ts"
    } else {
        "src/refundStore.ts"
    };
    let edited = std::fs::read_to_string(fx.root.join(other)).unwrap();
    write_file(&fx.root, other, &format!("{edited}// kept\n"));
    let (_, verdict, drift) = verify(&fx.root, &fp);
    assert_eq!(verdict, "reproduced");
    assert_eq!(drift, [format!("source {other} changed")]);
}

#[test]
fn a_secret_finding_is_fingerprinted_without_its_value() {
    let fx = Fixture::new("app");
    write_file(
        &fx.root,
        "src/keys.ts",
        "export const key = \"AKIAIOSFODNN7EXAMPLE\";\n",
    );
    fx.commit_all();
    let id = finding(&fx.root, "secrets:aws-access-key");
    let fp = fx.root.join("secret.finding");
    record(&fx.root, &id, &fp);
    let text = std::fs::read_to_string(&fp).unwrap();
    assert!(
        !text.contains("AKIAIOSFODNN7EXAMPLE") && !text.contains("AKIA"),
        "{text}"
    );
    assert_eq!(verify(&fx.root, &fp).1, "reproduced");
}

#[test]
fn a_corrupted_cut_oversized_or_foreign_fingerprint_is_refused() {
    let fx = Fixture::new("app");
    fx.commit_all();
    let id = finding(&fx.root, "no-circular");
    let fp = fx.root.join("c.finding");
    record(&fx.root, &id, &fp);
    let good = std::fs::read_to_string(&fp).unwrap();
    let bad = fx.root.join("bad.finding");
    for (text, why) in [
        (
            good.replacen("rule=no-circular", "rule=no-circulat", 1),
            "checksum does not match",
        ),
        (
            good[..good.len() / 2].to_string(),
            "checksum does not match",
        ),
        (
            good.replacen("skim-finding 1", "skim-replay 1", 1),
            "checksum does not match",
        ),
        (
            format!("{good}{}", "x".repeat(70 * 1024)),
            "larger than 65536 bytes",
        ),
        (
            "skim-finding 1\nsha256=0\n".to_string(),
            "checksum does not match",
        ),
    ] {
        std::fs::write(&bad, &text).unwrap();
        let r = skim(&fx.root, &["reproduce", "--verify", bad.to_str().unwrap()]);
        assert_eq!(r.code, 2, "{why}: {}", r.stderr);
        assert!(r.stderr.contains(why), "{why}: {}", r.stderr);
    }
    let r = skim(
        &fx.root,
        &[
            "reproduce",
            "--verify",
            fx.root.join("nope").to_str().unwrap(),
        ],
    );
    assert_eq!(r.code, 2, "{}", r.stderr);
    let r = skim(&fx.root, &["reproduce", "zz"]);
    assert_eq!(
        (r.code, r.stderr.as_str()),
        (2, "skim: give at least 4 characters of the finding id\n")
    );
    let r = skim(&fx.root, &["reproduce"]);
    assert_eq!(r.code, 2);
    assert!(
        r.stderr
            .starts_with("skim: reproduce takes <finding-id-prefix>"),
        "{}",
        r.stderr
    );
}
