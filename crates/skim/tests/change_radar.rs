//! skim radar change over synthetic git revisions: each of the eight checks on a change that shows it and on a near
//! miss that does not, renames, stable refs and bounded history, a repository whose configuration names programs
//! (none runs), and System-1 asked only with consent, with secrets redacted and replies never echoed.

mod support;

use std::path::Path;
use std::process::Command;

use serde_json::Value;
use skim::tmpdir::TmpDir;
use support::{skim_env, write_file};

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.email=t@t", "-c", "user.name=t"])
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn run(root: &Path, args: &[&str], env: &[(&str, &str)]) -> support::Run {
    skim_env(root, args, env)
}

/// skim as a shell without git settings of its own runs it: the harness's GIT_OPTIONAL_LOCKS=0 is not inherited, so
/// an index left as it was is skim's own doing.
fn run_plain(root: &Path, args: &[&str]) -> support::Run {
    let out = Command::new(support::BIN)
        .args(args)
        .arg("--root")
        .arg(root)
        .current_dir(root)
        .env_remove("GIT_OPTIONAL_LOCKS")
        .output()
        .unwrap();
    support::Run {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
}

fn json(r: &support::Run) -> Value {
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    serde_json::from_str(&r.stdout).unwrap()
}

fn candidates(v: &Value) -> Vec<(String, String)> {
    v["data"]["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["check"].as_str().unwrap().to_string(),
                c["target"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn base_files(root: &Path) {
    write_file(
        root,
        "tsconfig.json",
        "{\"compilerOptions\":{\"strict\":true}}\n",
    );
    write_file(root, ".gitignore", ".skim/\n");
    write_file(
        root,
        "src/price.ts",
        "export function price(n: number): number {\n  return n * 2;\n}\n",
    );
    for (f, name, op) in [("a", "cartTotal", "+"), ("b", "quote", "-")] {
        write_file(
            root,
            &format!("src/{f}.ts"),
            &format!(
                "import {{ price }} from \"./price\";\nexport function {name}(n: number): number {{\n  const x = n {op} 1;\n  return price(x);\n}}\n"
            ),
        );
    }
    write_file(
        root,
        "src/old.ts",
        "export function load(p: string): string {\n  return p.trim();\n}\n",
    );
    write_file(
        root,
        "src/app.ts",
        "import { load } from \"./old\";\nexport function main(): string {\n  return load(\" a \");\n}\n",
    );
    write_file(
        root,
        "src/schema.ts",
        "export const SCHEMA_VERSION = 3;\nexport function read(raw: string): number {\n  return JSON.parse(raw).n;\n}\nexport const FORMAT_VERSION = 2;\n",
    );
    write_file(
        root,
        "src/fetch.ts",
        "export function fetchUser(id: string): string {\n  return id;\n}\nexport function show(id: string): string {\n  return fetchUser(id);\n}\n",
    );
    write_file(
        root,
        "src/moved.ts",
        "export function stay(a: number): number {\n  return a + 1;\n}\n",
    );
    write_file(root, "src/one.ts", ONE_BASE);
    write_file(root, "src/two.ts", TWO_BASE);
}

const ONE_BASE: &str = "function twice(n: number): number {\n  return n * 2;\n}\nexport function once(n: number): number {\n  const x = n;\n  return twice(x);\n}\n";
const TWO_BASE: &str = "function half(n: number): number {\n  return n / 2;\n}\nexport function use(n: number): number {\n  return half(n);\n}\n";

fn patched_caller(name: &str, op: &str) -> String {
    format!(
        "import {{ price }} from \"./price\";\nexport function {name}(n: number): number {{\n  const x = n {op} 1;\n  if (x < 0) {{\n    return 0;\n  }}\n  return price(x);\n}}\n"
    )
}

/// A repository at a base commit tagged v1; returns its sha.
fn repo(label: &str, rules: &str) -> (TmpDir, String) {
    let root = TmpDir::canonical(label);
    base_files(&root);
    if !rules.is_empty() {
        write_file(&root, ".skim-rules.yaml", rules);
    }
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "feat: base"]);
    git(&root, &["tag", "v1"]);
    let base = git(&root, &["rev-parse", "HEAD"]);
    (root, base)
}

/// The change every check should flag, as the working tree: two callers patched around an unchanged price, a moved
/// function left re-exported, a version bump alone, a V2 beside its original, a retry layer over an unchanged
/// function, a one-implementation interface and a swallowed error; and a renamed file.
fn flagged_change(root: &Path) {
    write_file(root, "src/a.ts", &patched_caller("cartTotal", "+"));
    write_file(root, "src/b.ts", &patched_caller("quote", "-"));
    write_file(
        root,
        "src/new.ts",
        "export function load(p: string): string {\n  return p.trim().toLowerCase();\n}\n",
    );
    write_file(root, "src/old.ts", "export { load } from \"./new\";\n");
    write_file(
        root,
        "src/schema.ts",
        "export const SCHEMA_VERSION = 4;\nexport function read(raw: string): number {\n  try {\n    return JSON.parse(raw).n;\n  } catch {\n    return 0;\n  }\n}\nexport const FORMAT_VERSION = 1;\n",
    );
    write_file(
        root,
        "src/fetch.ts",
        "export function fetchUser(id: string): string {\n  return id;\n}\nexport function fetchUserV2(id: string): string {\n  return id.toUpperCase();\n}\nexport function retryFetch(id: string): string {\n  return fetchUser(id);\n}\nexport function show(id: string): string {\n  return retryFetch(id);\n}\n",
    );
    write_file(
        root,
        "src/port.ts",
        "export interface UserPort {\n  find(id: string): string;\n}\nexport class DbUsers implements UserPort {\n  find(id: string): string {\n    return id;\n  }\n}\nexport function lookup(p: UserPort, id: string): string {\n  return p.find(id);\n}\n",
    );
    git(root, &["mv", "src/moved.ts", "src/kept.ts"]);
}

const ALL: [&str; 8] = [
    "change_shape",
    "unneeded_compat_shim",
    "gratuitous_schema_version_bump",
    "half_migrated_intermediate_state",
    "accommodation_layer_workaround",
    "unchosen_guarantee_bloat",
    "over_abstraction_ceremony",
    "silent_fallback_or_swallowed_error",
];

#[test]
fn each_check_flags_its_change_with_facts_lines_and_context() {
    let (root, base) = repo("cr-flag", "radar:\n  change:\n    stage: prelaunch\n");
    flagged_change(&root);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "fix: patch callers"]);
    let head = git(&root, &["rev-parse", "HEAD"]);
    let v = json(&run(
        &root,
        &[
            "radar", "change", "--json", "--base", &base, "--head", &head,
        ],
        &[],
    ));
    let got = candidates(&v);
    assert_eq!(
        got,
        [
            ("change_shape", "src/price.ts:price"),
            ("unneeded_compat_shim", "src/old.ts"),
            (
                "gratuitous_schema_version_bump",
                "src/schema.ts:SCHEMA_VERSION"
            ),
            (
                "half_migrated_intermediate_state",
                "src/fetch.ts:fetchUserV2"
            ),
            ("accommodation_layer_workaround", "src/fetch.ts:retryFetch"),
            ("unchosen_guarantee_bloat", "src/fetch.ts:retryFetch"),
            ("over_abstraction_ceremony", "src/port.ts:UserPort"),
            ("silent_fallback_or_swallowed_error", "src/schema.ts:read"),
        ]
        .map(|(a, b)| (a.to_string(), b.to_string())),
        "{}",
        v["data"]
    );
    let c = &v["data"]["candidates"];
    assert_eq!(c[0]["facts"]["patched call sites"], 2);
    assert_eq!(
        c[0]["evidence"],
        serde_json::json!(["src/a.ts:4 if (x < 0) {", "src/b.ts:4 if (x < 0) {"])
    );
    assert_eq!(
        c[1]["evidence"],
        serde_json::json!([
            "src/old.ts:1 export { load } from \"./new\";",
            "was src/old.ts:1 export function load(p: string): string {"
        ])
    );
    assert_eq!(
        c[1]["context"][0],
        "project stage: prelaunch (.skim-rules.yaml radar.change.stage)"
    );
    assert!(
        !c[1]["uncertainty"]
            .to_string()
            .contains("released consumers"),
        "a prelaunch project has no released consumer: {}",
        c[1]
    );
    assert_eq!(
        (c[2]["facts"]["from"].as_u64(), c[2]["facts"]["to"].as_u64()),
        (Some(3), Some(4))
    );
    assert_eq!(
        c[2]["evidence"][1],
        "was src/schema.ts:1 export const SCHEMA_VERSION = 3;"
    );
    assert_eq!(
        (
            c[3]["facts"]["old callers"].as_u64(),
            c[3]["facts"]["new callers"].as_u64()
        ),
        (Some(1), Some(0))
    );
    assert_eq!(c[4]["facts"]["rerouted callers"], 1);
    assert!(
        c[5]["subject"]
            .as_str()
            .unwrap()
            .starts_with("retry machinery added")
    );
    assert_eq!(
        (
            c[6]["facts"]["implementations"].as_u64(),
            c[6]["facts"]["call sites"].as_u64(),
            c[6]["facts"]["consumer files"].as_u64()
        ),
        (Some(1), Some(1), Some(0))
    );
    assert_eq!(
        c[7]["evidence"],
        serde_json::json!(["src/schema.ts:5 } catch {", "src/schema.ts:6 return 0;"])
    );
    assert!(
        c[7]["context"][1]
            .as_str()
            .unwrap()
            .starts_with("blast: exported function"),
        "{}",
        c[7]
    );
    // the rename is a move: its function is neither added nor a successor
    assert_eq!(
        v["data"]["renames"],
        serde_json::json!([{"from": "src/moved.ts", "to": "src/kept.ts"}])
    );
    assert!(!v["data"].to_string().contains("src/kept.ts:stay"));
    // radar change is advice: check, its gates and the blast exit code do not see it
    let text = run(
        &root,
        &["radar", "change", "--base", &base, "--head", &head],
        &[],
    );
    assert_eq!(text.code, 0);
    assert!(
        text.stdout.contains("## over_abstraction_ceremony (1)"),
        "{}",
        text.stdout
    );
}

/// The near miss of every check, committed with the project's own answers in .skim-rules.yaml: the callee is fixed
/// together with its callers and a lone caller's guard is no pattern, a moved function's old file stays without
/// re-exporting it, the version bump comes with a migration, the V2 replaces its original, a wrapper's target changes
/// too, retry is a chosen guarantee, the interface has two implementations and the catch rethrows.
#[test]
fn near_misses_are_not_flagged() {
    let (root, base) = repo(
        "cr-miss",
        "radar:\n  change:\n    stage: published\n    guarantees: [retry]\n",
    );
    write_file(
        &root,
        "src/price.ts",
        "export function price(n: number): number {\n  return Math.max(n, 0) * 2;\n}\n",
    );
    write_file(&root, "src/a.ts", &patched_caller("cartTotal", "+"));
    write_file(&root, "src/b.ts", &patched_caller("quote", "-"));
    write_file(
        &root,
        "src/old.ts",
        "export function other(): number {\n  return 1;\n}\n",
    );
    write_file(
        &root,
        "src/one.ts",
        "function twice(n: number): number {\n  return n * 2;\n}\nexport function once(n: number): number {\n  const x = n;\n  if (x < 0) {\n    return 0;\n  }\n  return twice(x);\n}\n",
    );
    write_file(
        &root,
        "src/two.ts",
        "function half(n: number): number {\n  return Math.floor(n / 2);\n}\nexport function halfChecked(n: number): number {\n  return half(n);\n}\nexport function use(n: number): number {\n  return halfChecked(n);\n}\n",
    );
    write_file(
        &root,
        "src/new.ts",
        "export function load(p: string): string {\n  return p.trim().toLowerCase();\n}\n",
    );
    write_file(
        &root,
        "src/app.ts",
        "import { load } from \"./new\";\nexport function main(): string {\n  return load(\" a \");\n}\n",
    );
    write_file(
        &root,
        "src/schema.ts",
        "export const SCHEMA_VERSION = 4;\nexport function read(raw: string): number {\n  try {\n    return JSON.parse(raw).n;\n  } catch (e) {\n    throw new Error(\"bad record\", { cause: e });\n  }\n}\n",
    );
    write_file(
        &root,
        "migrations/004_add_email.sql",
        "ALTER TABLE users ADD COLUMN email TEXT;\n",
    );
    write_file(
        &root,
        "src/fetch.ts",
        "export function fetchUserV2(id: string): string {\n  return id.toUpperCase();\n}\nexport function safeFetch(id: string): string {\n  return fetchUserV2(id);\n}\nexport function retryLater(id: string): string {\n  return id;\n}\nexport function show(id: string): string {\n  return safeFetch(id);\n}\n",
    );
    write_file(
        &root,
        "src/port.ts",
        "export interface UserPort {\n  find(id: string): string;\n}\nexport class DbUsers implements UserPort {\n  find(id: string): string {\n    return id;\n  }\n}\nexport class CacheUsers implements UserPort {\n  find(id: string): string {\n    return id + \"!\";\n  }\n}\nexport function lookup(p: UserPort, id: string): string {\n  return p.find(id);\n}\n",
    );
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "fix: in the owners"]);
    let v = json(&run(
        &root,
        &[
            "radar", "change", "--json", "--base", &base, "--head", "HEAD",
        ],
        &[],
    ));
    let got = candidates(&v);
    // cacheUsers names a cache: the only guarantee the project did not choose
    assert_eq!(
        got,
        [(
            "unchosen_guarantee_bloat".to_string(),
            "src/port.ts:CacheUsers".to_string()
        )],
        "{}",
        v["data"]
    );
    assert!(
        v["data"]["candidates"][0]["uncertainty"]
            .to_string()
            .contains("names of the new symbols only")
    );
}

/// A version raised beside DDL in another file, beside a migration file, or beside DDL in its own file is a schema
/// change, not a gratuitous bump.
#[test]
fn version_bumps_with_a_schema_change_are_not_flagged() {
    let (root, _) = repo("cr-bump", "");
    write_file(&root, "src/db.ts", DB_BASE);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "feat: db"]);
    let steps: [(&str, &str, &str); 3] = [
        (
            "src/db.ts",
            "export function init(db: { exec(s: string): void }): void {\n  db.exec(\"CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT)\");\n}\n",
            "4",
        ),
        (
            "migrations/005_index.sql",
            "CREATE INDEX users_email ON users (email);\n",
            "5",
        ),
        ("src/schema.ts", "", "6"),
    ];
    for (file, text, to) in steps {
        let before = git(&root, &["rev-parse", "HEAD"]);
        let ddl = if text.is_empty() {
            "export const DDL = \"ALTER TABLE users ADD COLUMN name TEXT\";\n"
        } else {
            write_file(&root, file, text);
            ""
        };
        write_file(
            &root,
            "src/schema.ts",
            &format!(
                "export const SCHEMA_VERSION = {to};\nexport function read(raw: string): number {{\n  return JSON.parse(raw).n;\n}}\nexport const FORMAT_VERSION = 2;\n{ddl}"
            ),
        );
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-qm", &format!("feat: schema {to}")]);
        let v = json(&run(
            &root,
            &[
                "radar", "change", "--json", "--base", &before, "--head", "HEAD",
            ],
            &[],
        ));
        assert!(
            !candidates(&v)
                .iter()
                .any(|(c, _)| c == "gratuitous_schema_version_bump"),
            "{file}: {}",
            v["data"]
        );
    }
}

const DB_BASE: &str = "export function init(db: { exec(s: string): void }): void {\n  db.exec(\"CREATE TABLE users (id INTEGER PRIMARY KEY)\");\n}\n";

#[test]
fn expected_candidates_are_listed_apart_and_refs_and_history_are_stable() {
    let (root, base) = repo(
        "cr-refs",
        "radar:\n  change:\n    expected:\n      - check: silent_fallback_or_swallowed_error\n        target: '^src/schema\\.ts:read$'\n        note: a corrupt record reads as zero by contract\n",
    );
    flagged_change(&root);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "fix: patch callers"]);
    for i in 0..21 {
        write_file(&root, "notes.md", &format!("note {i}\n"));
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-qm", &format!("docs: note {i}")]);
    }
    git(&root, &["branch", "topic"]);
    let by_sha = run(
        &root,
        &[
            "radar",
            "change",
            "--json",
            "--base",
            &base,
            "--head",
            &git(&root, &["rev-parse", "HEAD"]),
        ],
        &[],
    );
    let by_ref = run(
        &root,
        &[
            "radar", "change", "--json", "--base", "v1", "--head", "topic",
        ],
        &[],
    );
    let v = json(&by_sha);
    assert_eq!(
        by_ref.stdout, by_sha.stdout,
        "refs resolve to the same commits"
    );
    assert_eq!(
        run(
            &root,
            &[
                "radar", "change", "--json", "--base", "v1", "--head", "topic"
            ],
            &[]
        )
        .stdout,
        by_ref.stdout,
        "deterministic"
    );
    assert_eq!(v["data"]["commits"]["total"], 22);
    assert_eq!(v["data"]["commits"]["listed"].as_array().unwrap().len(), 20);
    let text = run(
        &root,
        &["radar", "change", "--base", "v1", "--head", "topic"],
        &[],
    );
    assert!(
        text.stdout
            .contains("caveat: candidates come from the net change base..head, not each commit"),
        "{}",
        text.stdout
    );
    assert!(
        text.stdout.contains("... 2 older commit(s) not listed"),
        "{}",
        text.stdout
    );
    let silent = v["data"]["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == "silent_fallback_or_swallowed_error")
        .unwrap();
    assert_eq!(
        silent["expected"],
        "a corrupt record reads as zero by contract"
    );
    assert!(text.stdout.contains("## Expected (1)"), "{}", text.stdout);
    assert!(
        !text
            .stdout
            .contains("## silent_fallback_or_swallowed_error"),
        "{}",
        text.stdout
    );
    // without a declared stage, compatibility candidates say whether consumers exist is unknown
    assert!(
        text.stdout.contains("radar.change.stage is not set"),
        "{}",
        text.stdout
    );
    // an option-like ref is a revision name, never an option
    let planted = root.join("planted");
    let bad = run(
        &root,
        &[
            "radar",
            "change",
            &format!("--base=--output={}", planted.display()),
        ],
        &[],
    );
    assert_ne!(bad.code, 0);
    assert!(
        bad.stderr.contains("unknown git revision"),
        "{}",
        bad.stderr
    );
    assert!(!planted.exists());
    let mixed = run(&root, &["radar", "outliers", "--base", "v1"], &[]);
    assert_eq!(mixed.code, 2);
    assert!(
        mixed.stderr.contains("belong to the change view"),
        "{}",
        mixed.stderr
    );
}

fn marker_script(dir: &Path, name: &str) -> String {
    let p = dir.join(format!("{name}.sh"));
    std::fs::write(
        &p,
        format!("#!/bin/sh\ntouch \"{}/MARK_{name}\"\ncat\n", dir.display()),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p.display().to_string()
}

/// The repository's configuration names programs for every hook git has: fsmonitor, hooks, clean/smudge/process
/// filters (one in an included file, one under a name -c cannot spell), a textconv and an external diff. Reading a
/// committed head, the staged tree and the working tree with an untracked file runs none of them and leaves the
/// repository's index as it was.
#[test]
fn the_repository_configuration_runs_no_program() {
    let (root, base) = repo("cr-hostile", "");
    flagged_change(&root);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "fix: patch callers"]);
    let marks = TmpDir::canonical("cr-marks");
    let hooks = marks.join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    for h in [
        "pre-commit",
        "post-checkout",
        "post-index-change",
        "reference-transaction",
        "fsmonitor-watchman",
    ] {
        let s = marker_script(&marks, h);
        std::fs::copy(&s, hooks.join(h)).unwrap();
    }
    let program = |n: &str| marker_script(&marks, n);
    let config = [
        ("core.fsmonitor", program("fsmonitor")),
        ("core.hooksPath", hooks.display().to_string()),
        ("filter.evil.clean", program("clean")),
        ("filter.evil.smudge", program("smudge")),
        ("filter.evil.process", program("process")),
        ("filter.evil.required", "true".to_string()),
        ("filter.a=b.clean", program("clean_eq")),
        ("filter.a=b.smudge", program("smudge_eq")),
        ("diff.evil.textconv", program("textconv")),
        ("diff.evil.command", program("diffcmd")),
        ("diff.external", program("external")),
        ("include.path", marks.join("inc.cfg").display().to_string()),
    ];
    for (k, v) in &config {
        git(&root, &["config", k, v]);
    }
    std::fs::write(
        marks.join("inc.cfg"),
        format!(
            "[filter \"inc\"]\n\tclean = {}\n\tsmudge = {}\n",
            program("clean_inc"),
            program("smudge_inc")
        ),
    )
    .unwrap();
    std::fs::write(
        root.join(".git/info/attributes"),
        "*.ts filter=evil diff=evil\n*.md filter=a=b\n*.json filter=inc\n",
    )
    .unwrap();
    write_file(
        &root,
        "src/untracked.ts",
        "export function untracked(): number {\n  try {\n    return 1;\n  } catch {}\n  return 0;\n}\n",
    );
    write_file(&root, "src/a.ts", &patched_caller("cartTotal", "*"));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let index = std::fs::read(root.join(".git/index")).unwrap();
    let stamp = std::fs::metadata(root.join(".git/index"))
        .unwrap()
        .modified()
        .unwrap();
    let committed = run_plain(
        &root,
        &[
            "radar", "change", "--json", "--base", &base, "--head", "HEAD",
        ],
    );
    let worktree = run_plain(&root, &["radar", "change", "--json", "--base", &base]);
    let blast = run_plain(&root, &["blast", "--json", "--base", &base]);
    let marks_left: Vec<String> = std::fs::read_dir(&*marks)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("MARK_"))
        .collect();
    assert!(marks_left.is_empty(), "programs ran: {marks_left:?}");
    assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(
        std::fs::metadata(root.join(".git/index"))
            .unwrap()
            .modified()
            .unwrap(),
        stamp,
        "the repository's index is not rewritten"
    );
    assert_eq!(committed.code, 0, "{}", committed.stderr);
    assert!(blast.code <= 2, "{}", blast.stderr);
    let w = json(&worktree);
    let silent: Vec<&str> = w["data"]["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["check"] == "silent_fallback_or_swallowed_error")
        .map(|c| c["target"].as_str().unwrap())
        .collect();
    assert!(
        silent.contains(&"src/untracked.ts:untracked"),
        "{}",
        w["data"]
    );
}

const TOKEN: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

#[test]
fn system1_is_asked_only_with_consent_with_secrets_redacted_and_replies_never_echoed() {
    let (root, base) = repo("cr-s1", "radar:\n  change:\n    stage: prelaunch\n");
    flagged_change(&root);
    write_file(
        &root,
        "src/token.ts",
        &format!(
            "export function ping(): number {{\n  try {{\n    return 1;\n  }} catch {{}} // {TOKEN}\n  return 0;\n}}\n"
        ),
    );
    write_file(&root, ".env", "ENV_ONLY_VALUE=1\n");
    // working tree head: the session's own index, live files
    let plain = run(&root, &["radar", "change", "--json", "--base", &base], &[]);
    let p = json(&plain);
    assert!(
        p["data"]["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["decision"].is_null())
    );
    let mock = support::server(support::answer(0.9));
    let env = [
        ("SKIM_SYSTEM1_ENDPOINT", mock.url.as_str()),
        ("SKIM_SYSTEM1_MODEL", "subq-snap-1.3"),
    ];
    let dry = run(
        &root,
        &[
            "radar",
            "change",
            "--json",
            "--base",
            &base,
            "--system1",
            "subq",
            "--dry-run",
        ],
        &env,
    );
    assert_eq!((dry.code, mock.count()), (0, 0), "{}", dry.stderr);
    let planned: Vec<String> = json(&dry)["data"]["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["decision"]["body"].as_str().map(str::to_string))
        .collect();
    assert!(!planned.is_empty());
    assert!(
        planned.iter().all(|b| !b.contains(TOKEN)),
        "a planned request holds the redacted state only"
    );
    assert!(
        planned.iter().any(|b| b.contains("ghp_...[40 chars]")),
        "{planned:?}"
    );
    let judged = run(
        &root,
        &[
            "radar",
            "change",
            "--json",
            "--base",
            &base,
            "--system1",
            "subq",
        ],
        &env,
    );
    let v = json(&judged);
    assert_eq!(mock.count(), 1, "the candidates in one batch");
    let body = mock.bodies()[0].to_string();
    assert!(
        !body.contains(TOKEN) && body.contains("ghp_...[40 chars]"),
        "{body}"
    );
    assert!(
        !body.contains("ENV_ONLY_VALUE"),
        "an env file is never sent: {body}"
    );
    assert!(
        body.contains("\"type\":\"choice\""),
        "over_abstraction_ceremony asks a choice: {body}"
    );
    let strip = |v: &Value| -> Vec<Value> {
        v["data"]["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                let mut c = c.clone();
                c.as_object_mut().unwrap().remove("decision");
                c
            })
            .collect()
    };
    assert_eq!(strip(&v), strip(&p), "verdicts change no candidate");
    for c in v["data"]["candidates"].as_array().unwrap() {
        assert_eq!(c["decision"]["verdict"], "confirmed", "{c}");
    }
    let again = run(
        &root,
        &[
            "radar",
            "change",
            "--json",
            "--base",
            &base,
            "--system1",
            "subq",
        ],
        &env,
    );
    assert_eq!((again.code, mock.count()), (0, 1), "cached per candidate");
    // a reply's text never reaches the output; a failed request exits 1
    let down = support::server(|_| (503, format!("{{\"detail\":\"{}\"}}", support::CANARY)));
    let denv = [
        ("SKIM_SYSTEM1_ENDPOINT", down.url.as_str()),
        ("SKIM_SYSTEM1_MODEL", "subq-snap-1.3"),
    ];
    write_file(&root, "src/b.ts", &patched_caller("quote", "*"));
    let failed = run(
        &root,
        &[
            "radar",
            "change",
            "--json",
            "--base",
            &base,
            "--system1",
            "subq",
        ],
        &denv,
    );
    assert_eq!(failed.code, 1, "{}", failed.stderr);
    assert!(!failed.stdout.contains("CANARY") && !failed.stderr.contains("CANARY"));
    // Jev's wire on record takes one predicate: the choice is not sent, the predicates are, one per request
    let jev = support::server(support::answer(0.2));
    let jenv = [
        ("SKIM_SYSTEM1_ENDPOINT", jev.url.as_str()),
        ("SKIM_SYSTEM1_MODEL", "m1"),
    ];
    let j = json(&run(
        &root,
        &[
            "radar",
            "change",
            "--json",
            "--base",
            &base,
            "--system1",
            "jev",
        ],
        &jenv,
    ));
    let statuses: Vec<(String, String, String)> = j["data"]["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["check"].as_str().unwrap().to_string(),
                c["target"].as_str().unwrap().to_string(),
                c["decision"]["status"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    for (check, target, status) in &statuses {
        let want = if check == "over_abstraction_ceremony" {
            "skipped"
        } else {
            "answered"
        };
        assert_eq!(status, want, "{check} {target}");
    }
    assert_eq!(jev.count(), statuses.len() - 1);
    for b in jev.bodies() {
        assert_eq!(
            b["questions"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["real"]
        );
    }
}

#[test]
fn every_check_name_is_one_the_configuration_accepts() {
    let (root, _) = repo("cr-config", "");
    std::fs::write(
        root.join(".skim-rules.yaml"),
        "radar:\n  change:\n    stage: someday\n",
    )
    .unwrap();
    let bad = run(&root, &["radar", "change", "--base", "HEAD"], &[]);
    assert_ne!(bad.code, 0);
    assert!(bad.stderr.contains("radar.change.stage"), "{}", bad.stderr);
    for check in ALL {
        std::fs::write(
            root.join(".skim-rules.yaml"),
            format!("radar:\n  change:\n    expected:\n      - check: {check}\n        target: x\n        note: n\n"),
        )
        .unwrap();
        let ok = run(&root, &["radar", "change", "--base", "HEAD"], &[]);
        assert_eq!(ok.code, 0, "{check}: {}", ok.stderr);
    }
}
