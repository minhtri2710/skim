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
    assert_eq!(c[0]["facts"]["changed callers with a guard line"], 2);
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
            c[3]["facts"]["old resolved callers"].as_u64(),
            c[3]["facts"]["new resolved callers"].as_u64()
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
            c[6]["facts"]["resolved call sites"].as_u64(),
            c[6]["facts"]["resolved consumer files"].as_u64()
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

/// One candidate of a change from files to edits, both committed, then the same edits as the working tree of the base
/// (new files untracked): both say the same.
fn one(label: &str, files: &[(&str, &str)], edits: &[(&str, &str)], check: &str) -> Value {
    let root = TmpDir::canonical(label);
    write_file(&root, ".gitignore", ".skim/\nignored/\n");
    for (f, t) in files {
        write_file(&root, f, t);
    }
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "base"]);
    let base = git(&root, &["rev-parse", "HEAD"]);
    for (f, t) in edits {
        write_file(&root, f, t);
    }
    let pick = |args: &[&str]| {
        let v = json(&run(&root, args, &[]));
        let found: Vec<Value> = v["data"]["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["check"] == check)
            .cloned()
            .collect();
        assert_eq!(found.len(), 1, "{label}: {}", v["data"]);
        found[0].clone()
    };
    let tree = pick(&["radar", "change", "--json", "--base", &base]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "head"]);
    let commit = pick(&[
        "radar", "change", "--json", "--base", &base, "--head", "HEAD",
    ]);
    for key in ["subject", "facts", "uncertainty"] {
        assert_eq!(tree[key], commit[key], "{label}");
    }
    commit
}

/// Files as (path, text), and the counts a case expects: production, tests, unknown lines.
type Files<'a> = &'a [(&'a str, &'a str)];
type Counts = (u64, u64, u64);

const CLIENT: &str = "class Client:\n    def fetch(self, u):\n        return u\n";
const LAYER: (&str, &str) = (
    "app.py",
    "from client import Client\n\n\ndef logged(c: Client, u):\n    return c.fetch(u)\n\n\ndef main(c: Client):\n    return logged(c, 1)\n",
);
const DIRECT: (&str, &str) = (
    "app.py",
    "from client import Client\n\n\ndef main(c: Client):\n    return c.fetch(1)\n",
);
const PROJECT: (&str, &str) = ("pyproject.toml", "[project]\nname = \"p\"\n");

/// The callers a layer leaves behind: resolved ones are counted, tests apart; a call through a receiver of unknown type
/// is said to be unknown, whether the index guessed its target or has nothing about it.
#[test]
fn direct_callers_left_are_a_lower_bound_with_what_is_unknown_beside_it() {
    const TYPED: &str = "from client import Client\n\n\ndef typed(c: Client):\n    return c.fetch(2)\n\n\ndef twice(c: Client):\n    c.fetch(3)\n    return c.fetch(4)\n";
    const TEST: &str = "from client import Client\n\n\ndef test_fetch():\n    c = Client()\n    assert c.fetch(1) == 1\n";
    const GUESSED: &str = "import client\n\n\ndef guessed(o):\n    return o.fetch(5)\n";
    const UNSEEN: &str = "def unseen(o):\n    return o.fetch(6)\n";
    let cases: &[(&str, Files, Counts, &str)] = &[
        ("none", &[], (0, 0, 0), ""),
        ("typed", &[("typed.py", TYPED)], (2, 0, 0), ""),
        ("test", &[("tests/test_client.py", TEST)], (0, 1, 0), ""),
        (
            "guessed",
            &[("guessed.py", GUESSED)],
            (0, 0, 1),
            "1 more line(s) name client.py:Client.fetch without a resolved call or import of it (guessed.py:5)",
        ),
        (
            "unseen",
            &[("unseen.py", UNSEEN)],
            (0, 0, 1),
            "(unseen.py:2): whether they call it is unknown",
        ),
        (
            "nested",
            &[(
                "nested.py",
                "from client import Client\n\n\ndef nested(c: Client, o):\n    return c.fetch(o.fetch(1))\n",
            )],
            (1, 0, 1),
            "(nested.py:5)",
        ),
        (
            "mixed",
            &[
                ("typed.py", TYPED),
                ("tests/test_client.py", TEST),
                ("tests/test_other.py", UNSEEN),
                ("guessed.py", GUESSED),
                ("unseen.py", UNSEEN),
                (
                    "notes.md",
                    "Call fetch, then fetch again.\nPrefetch and fetched are other words.\n",
                ),
            ],
            (2, 1, 4),
            "4 more line(s) name client.py:Client.fetch without a resolved call or import of it (guessed.py:5, notes.md:1, unseen.py:2, ...; 1 in tests)",
        ),
    ];
    for (label, extra, (production, tests, unknown), text) in cases {
        let mut files = vec![PROJECT, ("client.py", CLIENT), DIRECT];
        files.extend(extra.iter().copied());
        let c = one(
            &format!("cr-left-{label}"),
            &files,
            &[LAYER],
            "accommodation_layer_workaround",
        );
        let f = &c["facts"];
        assert_eq!(
            (
                f["rerouted callers"].as_u64(),
                f["resolved direct callers left"].as_u64(),
                f["resolved direct test callers left"].as_u64(),
                f["unresolved lines"].as_u64()
            ),
            (Some(1), Some(*production), Some(*tests), Some(*unknown)),
            "{label}: {c}"
        );
        let said = c["uncertainty"].to_string();
        assert!(said.contains(text), "{label}: {said}");
        assert_eq!(said.contains("is unknown"), *unknown > 0, "{label}: {said}");
    }
}

/// A symbol's own recursion is no caller of it, and a ruby name ends in its ?, whatever follows.
#[test]
fn a_recursive_call_and_a_ruby_predicate_are_counted_right() {
    let c = one(
        "cr-left-recursive",
        &[
            PROJECT,
            (
                "client.py",
                "class Client:\n    def fetch(self, u):\n        return self.fetch(u - 1) if u else u\n",
            ),
            DIRECT,
        ],
        &[LAYER],
        "accommodation_layer_workaround",
    );
    assert_eq!(c["facts"]["resolved direct callers left"], 0, "{c}");
    assert_eq!(c["facts"]["unresolved lines"], 0, "{c}");
    let ts = |middle: &str, call: &str| {
        format!(
            "export function deep(n: number): number {{\n  return n ? deep(n - 1) : 0;\n}}\n{middle}export function main(n: number): number {{\n  return {call}(n);\n}}\n"
        )
    };
    let c = one(
        "cr-left-recursive-ts",
        &[
            ("tsconfig.json", "{\"compilerOptions\":{\"strict\":true}}\n"),
            ("src/a.ts", &ts("", "deep")),
        ],
        &[(
            "src/a.ts",
            &ts(
                "export function logged(n: number): number {\n  return deep(n);\n}\n",
                "logged",
            ),
        )],
        "accommodation_layer_workaround",
    );
    assert_eq!(c["facts"]["resolved direct callers left"], 0, "{c}");
    assert_eq!(c["facts"]["unresolved lines"], 0, "{c}");
    let c = one(
        "cr-left-ruby",
        &[
            (
                "box.rb",
                "def ready?(x)\n  x\nend\n\ndef main(x)\n  ready?(x)\nend\n",
            ),
            ("notes.txt", "ready ready? ready?now already?\n"),
            ("other.txt", "ready already\n"),
            ("tight.txt", "x=ready?now:later\n"),
        ],
        &[(
            "box.rb",
            "def ready?(x)\n  x\nend\n\ndef checked(x)\n  ready?(x)\nend\n\ndef main(x)\n  checked(x)\nend\n",
        )],
        "accommodation_layer_workaround",
    );
    assert_eq!(c["facts"]["unresolved lines"], 2, "{c}");
    assert!(
        c["uncertainty"]
            .to_string()
            .contains("(notes.txt:1, tight.txt:1)"),
        "{c}"
    );
}

/// "No caller left" stands only where the old name is in no other text of the head revision; the new one calling it, a
/// test, an import, a comment, a string or a call the index has nothing about each say what they are instead.
#[test]
fn no_caller_left_is_said_only_when_the_name_stands_nowhere_else() {
    const NONE: &str = "the old path has no caller left";
    let py = |name: &'static str| -> (String, String) {
        let old = format!("def {name}(p):\n    return p\n");
        let new = format!("{old}\n\ndef {name}_v2(p):\n    return p + 1\n");
        (old, new)
    };
    // label, name, other files, old callers in production and tests, unknown lines, said, whether none is left
    let cases: &[(&str, Files, Counts, &str, bool)] = &[
        (
            "none",
            &[("z.py", "def reload(load_all):\n    return load_all\n")],
            (0, 0, 0),
            NONE,
            true,
        ),
        (
            "typed",
            &[(
                "z.py",
                "from lib import load\n\n\ndef a():\n    return load(1)\n",
            )],
            (1, 0, 0),
            "",
            false,
        ),
        (
            "test",
            &[(
                "tests/test_z.py",
                "from lib import load\n\n\ndef test_a():\n    assert load(1)\n",
            )],
            (0, 1, 0),
            "",
            false,
        ),
        (
            "imported",
            &[("z.py", "from lib import load\n")],
            (0, 0, 0),
            "is imported; no call of it is resolved",
            false,
        ),
        (
            "comment",
            &[("z.py", "# see load\n")],
            (0, 0, 1),
            "(z.py:1)",
            false,
        ),
        (
            "value",
            &[(
                "z.py",
                "from lib import load\n\n\ndef a():\n    return map(load, [1])\n",
            )],
            (0, 0, 1),
            "(z.py:5)",
            false,
        ),
        (
            "dynamic",
            &[(
                "z.py",
                "import lib\n\n\ndef a():\n    return getattr(lib, \"load\")(1)\n",
            )],
            (0, 0, 1),
            "(z.py:5)",
            false,
        ),
        (
            "script",
            &[("run.txt", "python -c 'import lib; lib.load(1)'\n")],
            (0, 0, 1),
            "(run.txt:1)",
            false,
        ),
        (
            "ignored",
            &[("ignored/z.py", "load\n")],
            (0, 0, 0),
            NONE,
            true,
        ),
        (
            "shell",
            &[("run.sh", "echo $load\n")],
            (0, 0, 1),
            "(run.sh:1)",
            false,
        ),
        (
            "binary",
            &[("data.bin", "\0load\0")],
            (0, 0, 1),
            "(data.bin:1)",
            false,
        ),
    ];
    let (old, new) = py("load");
    for (label, extra, (production, tests, unknown), text, none) in cases {
        let mut files = vec![PROJECT, ("lib.py", old.as_str())];
        files.extend(extra.iter().copied());
        let c = one(
            &format!("cr-none-{label}"),
            &files,
            &[("lib.py", &new)],
            "half_migrated_intermediate_state",
        );
        let f = &c["facts"];
        assert_eq!(
            (
                f["old resolved callers"].as_u64(),
                f["old resolved test callers"].as_u64(),
                f["old unresolved lines"].as_u64()
            ),
            (Some(*production), Some(*tests), Some(*unknown)),
            "{label}: {c}"
        );
        let said = c["uncertainty"].to_string();
        assert!(said.contains(text), "{label}: {said}");
        assert_eq!(said.contains(NONE), *none, "{label}: {said}");
    }
    let c = one(
        "cr-none-alias",
        &[
            PROJECT,
            ("lib.py", &old),
            (
                "z.py",
                "from lib import load as get\n\n\ndef a():\n    return map(get, [1])\n",
            ),
        ],
        &[("lib.py", &new)],
        "half_migrated_intermediate_state",
    );
    let said = c["uncertainty"].to_string();
    assert!(
        said.contains("the old one is imported;") && !said.contains(NONE),
        "{said}"
    );
    let c = one(
        "cr-none-new-file",
        &[PROJECT, ("lib.py", &old)],
        &[("lib.py", &new), ("late.txt", "load\n")],
        "half_migrated_intermediate_state",
    );
    let said = c["uncertainty"].to_string();
    assert!(
        said.contains("(late.txt:1)") && !said.contains(NONE),
        "{said}"
    );
    let c = one(
        "cr-none-recursive",
        &[
            PROJECT,
            (
                "lib.py",
                "def load(p):\n    return load(p - 1) if p else 0\n",
            ),
        ],
        &[(
            "lib.py",
            "def load(p):\n    return load(p - 1) if p else 0\n\n\ndef load_v2(p):\n    return p\n",
        )],
        "half_migrated_intermediate_state",
    );
    let said = c["uncertainty"].to_string();
    assert!(
        said.contains("only the old one itself calls it") && !said.contains(NONE),
        "{said}"
    );
    let c = one(
        "cr-none-wraps",
        &[PROJECT, ("lib.py", &old)],
        &[(
            "lib.py",
            "def load(p):\n    return p\n\n\ndef load_v2(p):\n    return load(p)\n",
        )],
        "half_migrated_intermediate_state",
    );
    let said = c["uncertainty"].to_string();
    assert_eq!(c["facts"]["old resolved callers"], 0);
    assert!(
        said.contains("the new one itself calls the old one") && !said.contains(NONE),
        "{said}"
    );
}

/// A method may be called by a library whose source is not in the text: a visitor's hook, io.Reader, a plain method and
/// one that calls itself are never said to have no caller left.
#[test]
fn a_method_is_never_said_to_have_no_caller_left() {
    let cases: &[(&str, &str, &str, &str)] = &[
        (
            "hook",
            "v.py",
            "import ast\n\n\nclass V(ast.NodeVisitor):\n    def visit_Name(self, n):\n        return n\n",
            "\n    def visit_Name_v2(self, n):\n        return n\n",
        ),
        (
            "plain",
            "v.py",
            "class V:\n    def load(self, n):\n        return n\n",
            "\n    def load_v2(self, n):\n        return n\n",
        ),
        (
            "recursive",
            "v.py",
            "class V:\n    def load(self, n):\n        return self.load(n - 1) if n else n\n",
            "\n    def load_v2(self, n):\n        return n\n",
        ),
        (
            "reader",
            "v.go",
            "package v\n\ntype V struct{}\n\nfunc (v *V) Read(p []byte) (int, error) { return 0, nil }\n",
            "\nfunc (v *V) ReadV2(p []byte) (int, error) { return 1, nil }\n",
        ),
    ];
    for (label, file, old, added) in cases {
        let c = one(
            &format!("cr-method-{label}"),
            &[PROJECT, ("go.mod", "module v\n\ngo 1.22\n"), (file, old)],
            &[(file, &format!("{old}{added}"))],
            "half_migrated_intermediate_state",
        );
        assert_eq!(c["facts"]["old resolved callers"], 0, "{label}: {c}");
        assert_eq!(c["facts"]["old unresolved lines"], 0, "{label}: {c}");
        let said = c["uncertainty"].to_string();
        assert!(
            said.contains("may be called through a base type")
                && !said.contains("no caller left")
                && !said.contains("only the old one itself"),
            "{label}: {said}"
        );
    }
}

/// A name is matched as the language writes it: $ is a letter in JavaScript, a non-ASCII letter is one everywhere, a
/// ruby name may end in ?. An unresolved call in TypeScript is unknown too, and a name no call spells is never "none".
#[test]
fn names_are_matched_as_their_language_writes_them() {
    const NONE: &str = "no caller left";
    const TS: (&str, &str) = ("tsconfig.json", "{\"compilerOptions\":{\"strict\":true}}\n");
    let f = |n: &str| format!("export function {n}(a: number): number {{\n  return a;\n}}\n");
    // label, language file, old and new text, another file, its line is unknown, none is left
    let dollar = (f("get$"), format!("{}{}", f("get$"), f("get$V2")));
    let plain = (f("get"), format!("{}{}", f("get"), f("getV2")));
    let accent = (
        f("caf\u{e9}"),
        format!("{}{}", f("caf\u{e9}"), f("caf\u{e9}V2")),
    );
    type Texts = (String, String);
    let cases: &[(&str, &Texts, &str, u64, bool)] = &[
        (
            "dollar-other",
            &dollar,
            "const x = \"get get$x $get$\";\n",
            0,
            true,
        ),
        (
            "dollar",
            &dollar,
            "export const x = (o: any) => o.get$(1);\n",
            1,
            false,
        ),
        (
            "plain-other",
            &plain,
            "const x = \"get$ $get getA \u{e9}get\";\n",
            0,
            true,
        ),
        (
            "plain-any",
            &plain,
            "export const x = (o: any) => o.get(1);\n",
            1,
            false,
        ),
        // no claim of none for a name another encoding could spell otherwise
        ("accent-other", &accent, "const x = \"caf\";\n", 0, false),
        (
            "accent",
            &accent,
            "export const x = (o: any) => o.caf\u{e9}(1);\n",
            1,
            false,
        ),
    ];
    for (label, (old, new), other, unknown, none) in cases {
        let c = one(
            &format!("cr-name-{label}"),
            &[TS, ("src/a.ts", old), ("src/z.ts", other)],
            &[("src/a.ts", new)],
            "half_migrated_intermediate_state",
        );
        assert_eq!(c["facts"]["old unresolved lines"], *unknown, "{label}: {c}");
        assert_eq!(
            c["uncertainty"].to_string().contains(NONE),
            *none,
            "{label}: {c}"
        );
    }
}

/// The search of the head revision runs no program and answers the same under settings that change what git grep prints,
/// and a file git cannot read makes the count unknown, never complete.
#[test]
fn the_search_for_a_name_ignores_grep_settings_and_never_hides_what_it_could_not_read() {
    let root = TmpDir::canonical("cr-grep");
    write_file(&root, ".gitignore", ".skim/\n");
    write_file(&root, PROJECT.0, PROJECT.1);
    write_file(&root, "lib.py", "def load(p):\n    return p\n");
    write_file(&root, "sub/z.txt", "load\nLOAD\n");
    write_file(&root, "sub/other.txt", "nothing here\n");
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "base"]);
    let base = git(&root, &["rev-parse", "HEAD"]);
    write_file(
        &root,
        "lib.py",
        "def load(p):\n    return p\n\n\ndef load_v2(p):\n    return p + 1\n",
    );
    git(&root, &["commit", "-qam", "head"]);
    let args = [
        "radar", "change", "--json", "--base", &base, "--head", "HEAD",
    ];
    let plain = json(&run(&root, &args, &[]))["data"].clone();
    assert_eq!(
        plain["candidates"][0]["facts"]["old unresolved lines"], 1,
        "{plain}"
    );
    let marks = TmpDir::canonical("cr-grep-marks");
    for (k, v) in [
        ("grep.patternType", "perl"),
        ("grep.extendedRegexp", "true"),
        ("grep.lineNumber", "false"),
        ("grep.column", "true"),
        ("grep.fullName", "false"),
        ("grep.fallbackToNoIndex", "true"),
        ("submodule.recurse", "true"),
        ("color.ui", "always"),
        ("color.grep", "always"),
        ("core.quotePath", "true"),
        ("core.pager", &marker_script(&marks, "pager")),
        ("pager.grep", &marker_script(&marks, "pagergrep")),
        ("diff.evil.textconv", &marker_script(&marks, "textconv")),
        (
            "alias.grep",
            &format!("!{}", marker_script(&marks, "alias")),
        ),
    ] {
        git(&root, &["config", k, v]);
    }
    std::fs::write(root.join(".git/info/attributes"), "*.txt diff=evil -text\n").unwrap();
    let hostile = json(&run(&root, &args, &[]))["data"].clone();
    assert_eq!(hostile["candidates"], plain["candidates"]);
    let ran: Vec<_> = std::fs::read_dir(&*marks)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("MARK_"))
        .collect();
    assert!(ran.is_empty(), "{ran:?}");
    // the indexes are cached: only the search reads the object
    let id = git(&root, &["rev-parse", "HEAD:sub/other.txt"]);
    std::fs::remove_file(root.join(format!(".git/objects/{}/{}", &id[..2], &id[2..]))).unwrap();
    let broken = json(&run(&root, &args, &[]))["data"].clone();
    let c = &broken["candidates"][0];
    assert!(c["facts"].get("old unresolved lines").is_none(), "{c}");
    let said = c["uncertainty"].to_string();
    assert!(
        said.contains("at least 1 more line(s) name lib.py:load")
            && said.contains("git could not read every file"),
        "{said}"
    );
}

/// The other counts of callers in a candidate are resolved ones too, with tests apart.
#[test]
fn every_caller_count_is_resolved_with_tests_apart() {
    const LIB: &str = "class Client:\n    def fetch(self, u):\n        return u\n";
    let caller = |guard: bool, how: &str| {
        let body = if guard {
            "    if u is None:\n        return None\n"
        } else {
            ""
        };
        format!(
            "import lib\nfrom lib import Client\n\n\ndef go({how}, u):\n{body}    return c.fetch(u)\n"
        )
    };
    let c = one(
        "cr-shape",
        &[
            PROJECT,
            ("lib.py", LIB),
            ("a.py", &caller(false, "c: Client")),
            ("b.py", &caller(false, "c")),
            ("d.py", &caller(false, "c: Client")),
            ("tests/test_a.py", &caller(false, "c: Client")),
        ],
        &[
            ("a.py", &caller(true, "c: Client")),
            ("b.py", &caller(true, "c")),
        ],
        "change_shape",
    );
    assert_eq!(
        c["facts"],
        serde_json::json!({"changed callers with a guard line": 2, "resolved callers": 2, "resolved test callers": 1})
    );
    assert!(
        c["uncertainty"].to_string().contains(
            "in 1 of these callers the call of lib.py:Client.fetch is matched by name only"
        ),
        "{c}"
    );
    let c = one(
        "cr-abstract",
        &[PROJECT, ("z.py", "x = 1\n")],
        &[
            (
                "port.py",
                "from abc import ABC, abstractmethod\n\n\nclass Port(ABC):\n    @abstractmethod\n    def send(self, m):\n        ...\n",
            ),
            (
                "use.py",
                "from port import Port\n\n\ndef a(p: Port):\n    p.send(1)\n    return p.send(2)\n\n\ndef b(p):\n    return p.send(3)\n",
            ),
            (
                "tests/test_use.py",
                "from port import Port\n\n\ndef test_a(p: Port):\n    p.send(1)\n",
            ),
        ],
        "over_abstraction_ceremony",
    );
    let f = &c["facts"];
    assert_eq!(
        (
            f["resolved call sites"].as_u64(),
            f["resolved test call sites"].as_u64(),
            f["resolved consumer files"].as_u64(),
            f["resolved test consumer files"].as_u64()
        ),
        (Some(2), Some(1), Some(1), Some(1)),
        "{c}"
    );
}

/// The candidates of one check in the change from files to edits, both committed.
fn all(label: &str, files: Files, edits: Files, check: &str, more: &[&str]) -> Vec<Value> {
    whole(label, files, edits, more)["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["check"] == check)
        .cloned()
        .collect()
}

/// The report of the change from files to edits, both committed.
fn whole(label: &str, files: Files, edits: Files, more: &[&str]) -> Value {
    let root = TmpDir::canonical(label);
    write_file(&root, ".gitignore", ".skim/\n");
    for (f, t) in files {
        write_file(&root, f, t);
    }
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "base"]);
    let base = git(&root, &["rev-parse", "HEAD"]);
    for (f, t) in edits {
        write_file(&root, f, t);
    }
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "head"]);
    let mut args = vec![
        "radar", "change", "--json", "--base", &base, "--head", "HEAD",
    ];
    args.extend(more);
    json(&run(&root, &args, &[]))["data"].clone()
}

const STRICT: (&str, &str) = (
    "tsconfig.json",
    "{\"compilerOptions\":{\"strict\":true,\"target\":\"es2022\"}}\n",
);

/// TypeScript stores a call of a parameter or of a returned method as one of the function around its declaration. It is a
/// caller only where the function is called itself, on whatever line of the call its name stands.
#[test]
fn a_call_of_a_parameter_or_a_returned_method_is_no_call_of_the_function_around_it() {
    const V2: &str = "export function makeV2(): number {\n  return 2;\n}\n";
    const MAKE: &str = "export function make(): () => number {\n  return () => 1;\n}\n";
    let cases: &[(&str, Files, u64)] = &[
        (
            "parameter",
            &[(
                "src/a.ts",
                "export function make(f: () => number) {\n  function inner(): number {\n    return f();\n  }\n  return inner;\n}\n",
            )],
            0,
        ),
        (
            "method",
            &[(
                "src/a.ts",
                "export function make() {\n  return {\n    get(): number {\n      return 1;\n    },\n  };\n}\ntype Made = ReturnType<typeof make>;\nexport function use(h: Made): number {\n  return h.get();\n}\n",
            )],
            0,
        ),
        (
            "twice",
            &[(
                "src/a.ts",
                &format!("{MAKE}export function go(): number {{\n  return make()();\n}}\n"),
            )],
            1,
        ),
        (
            "lines",
            &[
                ("src/a.ts", MAKE),
                (
                    "src/b.ts",
                    "import * as lib from \"./a\";\nexport function go(): number {\n  return lib\n    .make()();\n}\n",
                ),
            ],
            1,
        ),
    ];
    for (label, files, callers) in cases {
        let mut base = vec![STRICT];
        base.extend(files.iter().copied());
        let head = format!("{}{V2}", files[0].1);
        let c = one(
            &format!("cr-around-{label}"),
            &base,
            &[(files[0].0, &head)],
            "half_migrated_intermediate_state",
        );
        assert_eq!(c["facts"]["old resolved callers"], *callers, "{label}: {c}");
        assert_eq!(
            c["uncertainty"].to_string().contains("no caller left"),
            label == &"parameter",
            "{label}: {c}"
        );
    }
}

/// Call sites are bounded by the calls of the function itself, over all its caller stores for it.
#[test]
fn a_call_site_of_a_factory_is_a_call_of_the_factory() {
    let c = one(
        "cr-sites-factory",
        &[STRICT, ("src/z.ts", "export const z = 1;\n")],
        &[(
            "src/a.ts",
            "export class Box {\n  n = 1;\n}\nexport function makeBox(n: number) {\n  const box = new Box();\n  return {\n    get(): number {\n      return box.n + n;\n    },\n  };\n}\nexport function go(): number {\n  const h = makeBox(1);\n  return h.get();\n}\n",
        )],
        "over_abstraction_ceremony",
    );
    assert_eq!(c["facts"]["resolved call sites"], 1, "{c}");
}

/// A setter is no reader of its getter.
#[test]
fn a_setter_is_no_caller_of_its_getter() {
    const BOX: &str = "export class Box {\n  private n = 1;\n  get value(): number {\n    return this.n;\n  }\n  set value(v: number) {\n    this.n = v;\n  }\n}\n";
    let c = one(
        "cr-setter",
        &[
            STRICT,
            ("src/box.ts", BOX),
            (
                "src/a.ts",
                "import { Box } from \"./box\";\nexport function main(b: Box): number {\n  return b.value;\n}\n",
            ),
        ],
        &[(
            "src/a.ts",
            "import { Box } from \"./box\";\nexport function logged(b: Box): number {\n  return b.value;\n}\nexport function main(b: Box): number {\n  return logged(b);\n}\n",
        )],
        "accommodation_layer_workaround",
    );
    assert_eq!(c["facts"]["resolved direct callers left"], 0, "{c}");
}

/// Every call a claim rests on that is matched by name only is named: before the change, after it and in the layer.
#[test]
fn each_guessed_call_a_claim_rests_on_is_named() {
    let file = |body: &str| format!("import client\nfrom client import Client\n\n\n{body}");
    let base = |who: &str| file(&format!("def main({who}):\n    return c.fetch(1)\n"));
    let head = |who: &str, inner: &str| {
        file(&format!(
            "def logged({inner}, u):\n    return c.fetch(u)\n\n\ndef main({who}):\n    return logged(c, 1)\n"
        ))
    };
    for (label, base, head, said) in [
        (
            "none",
            base("c: Client"),
            head("c: Client", "c: Client"),
            "",
        ),
        (
            "before",
            base("c"),
            head("c", "c: Client"),
            "in 1 of these callers the call before the change of client.py:Client.fetch is matched by name only",
        ),
        (
            "layer",
            base("c: Client"),
            head("c: Client", "c"),
            "the call app.py:logged makes of client.py:Client.fetch is matched by name only",
        ),
    ] {
        let c = one(
            &format!("cr-guess-{label}"),
            &[PROJECT, ("client.py", CLIENT), ("app.py", &base)],
            &[("app.py", &head)],
            "accommodation_layer_workaround",
        );
        let text = c["uncertainty"].to_string();
        assert!(text.contains(said), "{label}: {text}");
        assert_eq!(
            text.contains("matched by name only"),
            !said.is_empty(),
            "{label}: {text}"
        );
        assert!(!text.contains("receiver"), "{label}: {text}");
    }
}

fn guarded(name: &str, from: &str, guard: bool) -> String {
    // the body changes too: a comment alone leaves a function as it was
    let line = if guard {
        "  n += 1; // if it fits\n"
    } else {
        ""
    };
    format!(
        "import {{ price }} from \"{from}\";\nexport function {name}(n: number): number {{\n{line}  return price(n);\n}}\n"
    )
}

/// change_shape says what it read, an added line with a guard word, and calls a callee unchanged only when nothing in it
/// changed: no function nested in it, whatever file of the change it is in.
#[test]
fn change_shape_says_what_it_read_and_only_of_a_callee_that_is_unchanged() {
    const PRICE: &str = "export function price(n: number): number {\n  return n * 2;\n}\n";
    const NEST: &str = "export function price(n: number): number {\n  function twice(m: number): number {\n    return m * 2;\n  }\n  return twice(n);\n}\n";
    let nest = NEST.replace("m * 2", "m + m");
    let other = PRICE.replace("n * 2", "n + n");
    let lone = format!("{NEST}export function other(): number {{\n  return 1;\n}}\n");
    let lone_changed = lone.replace("return 1", "return 3");
    // label, where price is imported from, its text, other edits, more arguments, candidates
    type Shape<'a> = (&'a str, &'a str, &'a str, Files<'a>, &'a [&'a str], usize);
    let cases: &[Shape] = &[
        ("same", "price", PRICE, &[], &[], 1),
        ("nested", "price", NEST, &[("src/price.ts", &nest)], &[], 0),
        (
            "beside",
            "price",
            &lone,
            &[("src/price.ts", &lone_changed)],
            &[],
            1,
        ),
        (
            "scope",
            "../lib/price",
            PRICE,
            &[("lib/price.ts", &other)],
            &["--scope", "src"],
            0,
        ),
        (
            "scope-same",
            "../lib/price",
            PRICE,
            &[("lib/more.ts", "export const m = 1;\n")],
            &["--scope", "src"],
            1,
        ),
        (
            "test",
            "./price.test",
            PRICE,
            &[("src/price.test.ts", &other)],
            &[],
            0,
        ),
    ];
    for (label, from, price, edits, more, found) in cases {
        let from = if from.starts_with('.') {
            from.to_string()
        } else {
            format!("./{from}")
        };
        let path = match from.strip_prefix("../") {
            Some(p) => format!("{p}.ts"),
            None => format!("src/{}.ts", &from[2..]),
        };
        let (a, b) = (guarded("a", &from, false), guarded("b", &from, false));
        let (a2, b2) = (guarded("a", &from, true), guarded("b", &from, true));
        let mut head: Vec<(&str, &str)> = vec![("src/a.ts", &a2), ("src/b.ts", &b2)];
        head.extend(edits.iter().copied());
        let got = all(
            &format!("cr-shape-{label}"),
            &[STRICT, (&path, price), ("src/a.ts", &a), ("src/b.ts", &b)],
            &head,
            "change_shape",
            more,
        );
        assert_eq!(got.len(), *found, "{label}: {got:?}");
        for c in &got {
            let said = c.to_string();
            assert!(
                said.contains("2 changed callers of") && said.contains("have an added line with a guard word within 5 lines before or 3 after their call")
                    && said.contains("whether it is new or only moved, is not known"),
                "{label}: {said}"
            );
            assert!(
                !said.contains("gain a condition") && !said.contains("patched"),
                "{label}: {said}"
            );
        }
    }
}

/// A deprecation marker belongs to the declaration it stands before; a warning in a body says nothing about the function
/// around it; what moved is not new.
#[test]
fn a_deprecation_is_said_of_what_it_marks() {
    const TS: &str = "export class Box {\n  first(): number {\n    return 1;\n  }\n  second(): number {\n    return 2;\n  }\n}\nexport function free(): number {\n  return 3;\n}\n";
    let member = TS.replace("  second()", "  /**\n   * The second.\n   *\n   * @deprecated use first\n   * instead of it\n   */\n  second()");
    let long = TS.replace(
        "export function free",
        "/**\n * @deprecated use Box\n *\n * It stays for a while.\n */\nexport function free",
    );
    let prose = TS.replace(
        "export function free",
        "/** Nothing here is @deprecated yet. */\nexport function free",
    );
    let end = format!("{TS}/** @deprecated */\n");
    let marked = format!("{long}export function more(): number {{\n  return 4;\n}}\n");
    let moved = format!("export function more(): number {{\n  return 4;\n}}\n{long}");
    let reworded = long.replace("use Box", "use Box.first");
    const PY: &str = "import warnings\n\n\ndef keep(x):\n    return x\n";
    let warns = PY.replace(
        "    return x",
        "    warnings.warn(\"y is old\", DeprecationWarning)\n    return x",
    );
    let warns2 = warns.replace(
        "    warnings.warn",
        "    if x:\n        x = 1\n    warnings.warn",
    );
    let indented = warns.replace("    warnings.warn", "    if x:\n        warnings.warn");
    const JAVA: &str = "class Box {\n  int a() {\n    return 1;\n  }\n}\n";
    let java = JAVA.replace(
        "  int a()",
        "  @Deprecated(since = \"2\")\n  @SuppressWarnings(\"x\")\n  int a()",
    );
    // label, file, old and new text, target and what is said of it
    type Marked<'a> = (
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        Option<(&'a str, &'a str)>,
    );
    let cases: &[Marked] = &[
        (
            "member",
            "a.ts",
            TS,
            &member,
            Some((
                "a.ts:Box.second",
                "a.ts:Box.second is newly marked deprecated and stays",
            )),
        ),
        (
            "long",
            "a.ts",
            TS,
            &long,
            Some((
                "a.ts:free",
                "a.ts:free is newly marked deprecated and stays",
            )),
        ),
        ("prose", "a.ts", TS, &prose, None),
        (
            "end",
            "a.ts",
            TS,
            &end,
            Some(("a.ts:12", "what it marks could not be determined")),
        ),
        ("moved", "a.ts", &marked, &moved, None),
        ("reworded", "a.ts", &long, &reworded, None),
        ("indented", "k.py", &warns, &indented, None),
        (
            "java",
            "Box.java",
            JAVA,
            &java,
            Some((
                "Box.java:Box.a",
                "Box.java:Box.a is newly marked deprecated and stays",
            )),
        ),
        (
            "warning",
            "k.py",
            PY,
            &warns,
            Some((
                "k.py:keep",
                "an added line in k.py:keep names a deprecation; what it deprecates, if anything, is not known",
            )),
        ),
        ("warning-stays", "k.py", &warns, &warns2, None),
    ];
    for (label, file, old, new, want) in cases {
        let got = all(
            &format!("cr-dep-{label}"),
            &[STRICT, PROJECT, (file, old)],
            &[(file, new)],
            "unneeded_compat_shim",
            &[],
        );
        match want {
            None => assert!(got.is_empty(), "{label}: {got:?}"),
            Some((target, subject)) => {
                assert_eq!(got.len(), 1, "{label}: {got:?}");
                assert_eq!(got[0]["target"], *target, "{label}: {}", got[0]);
                assert!(
                    got[0]["subject"].as_str().unwrap().contains(subject),
                    "{label}: {}",
                    got[0]
                );
            }
        }
    }
}

/// The base index is read by the same rule: a call of a returned method was no call of the function around it, and a real
/// call was one, also when the index stores only the edge of the outer call.
#[test]
fn a_call_before_the_change_is_read_as_one_after_it() {
    const MAKE: &str = "export function make() {\n  return {\n    get(): number {\n      return 1;\n    },\n  };\n}\nexport type Made = ReturnType<typeof make>;\nexport function twice(): () => number {\n  return () => 2;\n}\n";
    let old = |body: &str| {
        format!(
            "import {{ make, twice }} from \"./make\";\nimport type {{ Made }} from \"./make\";\nexport const keep = [make, twice];\nexport function main(h: Made): number {{\n  return {body};\n}}\n"
        )
    };
    let new = |inner: &str| {
        format!(
            "import {{ make, twice }} from \"./make\";\nimport type {{ Made }} from \"./make\";\nexport const keep = [make, twice];\nexport function logged(h: Made): number {{\n  return {inner};\n}}\nexport function main(h: Made): number {{\n  return logged(h);\n}}\n"
        )
    };
    for (label, body, target) in [
        ("method", "h.get()", None),
        ("twice", "twice()()", Some("src/make.ts:twice")),
    ] {
        let got = all(
            &format!("cr-base-{label}"),
            &[STRICT, ("src/make.ts", MAKE), ("src/a.ts", &old(body))],
            &[("src/a.ts", &new(body))],
            "accommodation_layer_workaround",
            &[],
        );
        match target {
            None => assert!(got.is_empty(), "{label}: {got:?}"),
            Some(t) => {
                assert_eq!(got.len(), 1, "{label}: {got:?}");
                assert!(
                    got[0]["subject"].as_str().unwrap().contains(t),
                    "{label}: {}",
                    got[0]
                );
            }
        }
    }
}

/// A call matched by name only before the change is named, though the one after it is resolved.
#[test]
fn a_guessed_call_before_the_change_is_named_in_change_shape() {
    let caller = |who: &str, guard: bool| {
        let line = if guard {
            "    if u is None:\n        return None\n"
        } else {
            ""
        };
        format!(
            "import client\nfrom client import Client\n\n\ndef go({who}, u):\n{line}    return c.fetch(u)\n"
        )
    };
    let c = one(
        "cr-shape-before",
        &[
            PROJECT,
            ("client.py", CLIENT),
            ("a.py", &caller("c", false)),
            ("b.py", &caller("c: Client", false)),
        ],
        &[
            ("a.py", &caller("c: Client", true)),
            ("b.py", &caller("c: Client", true)),
        ],
        "change_shape",
    );
    let said = c["uncertainty"].to_string();
    assert!(
        said.contains("in 1 of these callers the call before the change of client.py:Client.fetch is matched by name only")
            && !said.contains("callers the call of client.py"),
        "{said}"
    );
}

/// When the search for a name is incomplete, a call of a parameter is still no line that names the function around it.
#[test]
fn a_refused_call_is_not_listed_as_a_line_that_names_the_function() {
    let root = TmpDir::canonical("cr-refused");
    const MAKE: &str = "export function make(f: () => number) {\n  function inner(): number {\n    return f();\n  }\n  return inner;\n}\n";
    write_file(&root, ".gitignore", ".skim/\n");
    write_file(&root, STRICT.0, STRICT.1);
    write_file(&root, "src/a.ts", MAKE);
    write_file(&root, "other.txt", "nothing here\n");
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "base"]);
    let base = git(&root, &["rev-parse", "HEAD"]);
    write_file(
        &root,
        "src/a.ts",
        &format!("{MAKE}export function makeV2(): number {{\n  return 2;\n}}\n"),
    );
    git(&root, &["commit", "-qam", "head"]);
    let args = [
        "radar", "change", "--json", "--base", &base, "--head", "HEAD",
    ];
    json(&run(&root, &args, &[]));
    let id = git(&root, &["rev-parse", "HEAD:other.txt"]);
    std::fs::remove_file(root.join(format!(".git/objects/{}/{}", &id[..2], &id[2..]))).unwrap();
    let v = json(&run(&root, &args, &[]))["data"].clone();
    let said = v["candidates"][0]["uncertainty"].to_string();
    assert!(
        said.contains("whether other lines call src/a.ts:make is unknown")
            && !said.contains("at least"),
        "{said}"
    );
}

/// A read of a getter is a call of it, and its line is no unknown one; the setter's declaration only names it.
#[test]
fn a_getter_that_is_read_is_called_there() {
    const BOX: &str = "export class Box {\n  private n = 1;\n  get value(): number {\n    return this.n;\n  }\n  set value(v: number) {\n    this.n = v;\n  }\n}\n";
    let c = one(
        "cr-getter",
        &[
            STRICT,
            ("src/box.ts", BOX),
            (
                "src/a.ts",
                "import { Box } from \"./box\";\nexport function main(b: Box): number {\n  return b.value;\n}\n",
            ),
            (
                "src/other.ts",
                "import { Box } from \"./box\";\nexport function other(b: Box): number {\n  return b.value;\n}\n",
            ),
        ],
        &[(
            "src/a.ts",
            "import { Box } from \"./box\";\nexport function logged(b: Box): number {\n  return b.value;\n}\nexport function main(b: Box): number {\n  return logged(b);\n}\n",
        )],
        "accommodation_layer_workaround",
    );
    assert_eq!(c["facts"]["resolved direct callers left"], 1, "{c}");
    assert_eq!(c["facts"]["unresolved lines"], 1, "{c}");
    assert!(
        c["uncertainty"].to_string().contains("(src/box.ts:6)"),
        "{c}"
    );
}

/// A callee with another decorator is changed, and one the index has no symbol of is not known to be unchanged in a file
/// the change touches (a getter an interface declares).
#[test]
fn a_callee_is_not_called_unchanged_when_that_is_not_known() {
    const LIB: &str = "import functools\n\n\ndef price(n):\n    return n\n";
    let cached = LIB.replace("def price", "@functools.lru_cache\ndef price");
    let py = |guard: bool| {
        let line = if guard {
            "    if n is None:\n        return 0\n"
        } else {
            ""
        };
        format!("from lib import price\n\n\ndef go(n):\n{line}    return price(n)\n")
    };
    const PORT: &str = "export interface Port {\n  get run(): (n: number) => number;\n}\n";
    let wider = PORT.replace("n: number)", "n: number | string)");
    let ts = |name: &str, guard: bool| {
        let line = if guard {
            "  if (n < 0) {\n    return 0;\n  }\n"
        } else {
            ""
        };
        format!(
            "import type {{ Port }} from \"./port\";\nexport function {name}(m: Port, n: number): number {{\n{line}  return m.run(n);\n}}\n"
        )
    };
    for (label, lib, port, found) in [
        ("same", LIB, PORT, 2),
        ("decorator", cached.as_str(), PORT, 1),
        ("no-symbol", LIB, wider.as_str(), 1),
    ] {
        let got = all(
            &format!("cr-known-{label}"),
            &[
                STRICT,
                PROJECT,
                ("lib.py", LIB),
                ("a.py", &py(false)),
                ("b.py", &py(false)),
                ("src/port.ts", PORT),
                ("src/a.ts", &ts("a", false)),
                ("src/b.ts", &ts("b", false)),
            ],
            &[
                ("lib.py", lib),
                ("a.py", &py(true)),
                ("b.py", &py(true)),
                ("src/port.ts", port),
                ("src/a.ts", &ts("a", true)),
                ("src/b.ts", &ts("b", true)),
            ],
            "change_shape",
            &[],
        );
        assert_eq!(got.len(), found, "{label}: {got:?}");
    }
}

const OLD: &str = "/** @deprecated use g */\nexport function f(): number {\n  return 1;\n}\n";
const BARE: &str = "export function f(): number {\n  return 1;\n}\n";
const REST: &str = "export function rest(): number {\n  return 9;\n}\n";

/// A symbol the change adds with its marker is not newly marked, and does not stay: it was not there.
#[test]
fn a_symbol_that_is_new_is_not_said_to_be_newly_marked() {
    const BOX: &str = "export class Box {\n  a(): number {\n    return 1;\n  }\n}\n";
    let member = BOX.replace(
        "  a()",
        "  /** @deprecated */\n  b(): number {\n    return 2;\n  }\n  a()",
    );
    let added = format!("{REST}{OLD}");
    for (label, old, new, target) in [
        ("function", REST, added.as_str(), "src/a.ts:f"),
        ("member", BOX, member.as_str(), "src/a.ts:Box.b"),
    ] {
        let got = all(
            &format!("cr-dep-new-{label}"),
            &[STRICT, ("src/a.ts", old)],
            &[("src/a.ts", new)],
            "unneeded_compat_shim",
            &[],
        );
        assert_eq!(got.len(), 1, "{label}: {got:?}");
        assert_eq!(
            got[0]["subject"],
            format!("{target} is added already marked deprecated"),
            "{label}"
        );
    }
}

/// Where a moved symbol was before counts in every changed file, judged or not, and nothing from there is reported.
#[test]
fn a_symbol_moved_from_a_file_that_is_not_judged_keeps_its_marker() {
    let with = |f: &str| format!("{f}{REST}");
    let other = BARE.replace("return 1", "return 7");
    let marked_other = OLD.replace("return 1", "return 7");
    // label, files that lose f with their text of it, f in src/new.ts, what is said of it
    type Moved<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a str, Option<&'a str>);
    const NEWLY: &str = "src/new.ts:f is newly marked deprecated and stays";
    const UNKNOWN: &str = "src/new.ts:f is marked deprecated";
    let cases: &[Moved] = &[
        ("scope", &[("lib/old.ts", OLD)], OLD, None),
        ("test", &[("src/old.test.ts", OLD)], OLD, None),
        ("scope-unmarked", &[("lib/old.ts", BARE)], OLD, Some(NEWLY)),
        // the text tells which one moved
        (
            "text",
            &[("lib/a.ts", &marked_other), ("lib/b.ts", BARE)],
            OLD,
            Some(NEWLY),
        ),
        // two of the same text, one marked; and one of another text: which was it?
        (
            "two",
            &[("lib/a.ts", OLD), ("lib/b.ts", BARE)],
            OLD,
            Some(UNKNOWN),
        ),
        ("other", &[("lib/a.ts", &other)], OLD, Some(UNKNOWN)),
    ];
    for (label, from, new, want) in cases {
        let old: Vec<(&str, String)> = from.iter().map(|(p, f)| (*p, with(f))).collect();
        let mut files = vec![STRICT, ("src/z.ts", "export const z = 1;\n")];
        files.extend(old.iter().map(|(p, t)| (*p, t.as_str())));
        let mut edits = vec![("src/new.ts", *new)];
        edits.extend(from.iter().map(|(p, _)| (*p, REST)));
        let got = all(
            &format!("cr-dep-from-{label}"),
            &files,
            &edits,
            "unneeded_compat_shim",
            &["--scope", "src"],
        );
        let Some(want) = want else {
            assert!(got.is_empty(), "{label}: {got:?}");
            continue;
        };
        assert_eq!(got.len(), 1, "{label}: {got:?}");
        assert_eq!(got[0]["subject"], *want, "{label}");
        assert_eq!(
            got[0]["uncertainty"]
                .to_string()
                .contains("whether it was marked before is not known"),
            *want == UNKNOWN,
            "{label}: {}",
            got[0]
        );
        assert!(!got[0].to_string().contains("lib/"), "{label}: {}", got[0]);
    }
}

/// A symbol that moved is the same one only with what is nested in it, as everywhere: edited inside, whether it is the
/// one that was marked is not known.
#[test]
fn a_moved_symbol_is_read_with_what_is_nested_in_it() {
    let f = |mark: &str, n: &str| {
        format!(
            "{mark}export function f(a: number): number {{\n  function h(x: number): number {{\n    return x + {n};\n  }}\n  return h(a);\n}}\n"
        )
    };
    let mark = "/** @deprecated use g */\n";
    for (label, new, said) in [("same", f(mark, "1"), 0), ("edited", f(mark, "2"), 1)] {
        let got = all(
            &format!("cr-dep-nested-{label}"),
            &[
                STRICT,
                ("src/a.ts", &format!("{}{REST}", f(mark, "1"))),
                ("src/z.ts", "export const z = 1;\n"),
            ],
            &[("src/a.ts", REST), ("src/new.ts", &new)],
            "unneeded_compat_shim",
            &[],
        );
        assert_eq!(got.len(), said, "{label}: {got:?}");
        if said == 1 {
            assert_eq!(got[0]["subject"], "src/new.ts:f is marked deprecated");
        }
    }
}

/// Without the old text (here longer than one read may be) whether a symbol was marked is not known, and said so.
#[test]
fn a_symbol_whose_old_text_cannot_be_read_is_not_said_to_be_newly_marked() {
    let long = format!(
        "{BARE}{}",
        "// a line of a long comment that goes\n".repeat(120_000)
    );
    assert!(long.len() > 4 << 20);
    let got = all(
        "cr-dep-unread",
        &[STRICT, ("src/a.ts", &long)],
        &[("src/a.ts", OLD)],
        "unneeded_compat_shim",
        &[],
    );
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0]["subject"], "src/a.ts:f is marked deprecated");
    assert!(
        got[0]["uncertainty"]
            .to_string()
            .contains("whether it was marked before is not known: git could not read its old text"),
        "{}",
        got[0]
    );
}

/// The second symbol of a name holds its line in its id. A line added above it makes it no other symbol: what is said of
/// its marker is what is said of a symbol with a name of its own.
#[test]
fn a_marker_on_one_of_several_symbols_of_a_name_is_read_against_the_same_symbol() {
    const JAVA: &str = "class R {\n  void old(int a) {\n    a++;\n  }\n  void old(String s) {\n    s.trim();\n  }\n}\n";
    let java = |from: &str, to: &str| JAVA.replace(from, to);
    let marked = java(
        "  void old(String",
        "  // why\n  @Deprecated\n  void old(String",
    );
    let above = java(
        "  void old(int",
        "  @Deprecated\n  void old(long l) {\n    l--;\n  }\n  void old(int",
    );
    let other = java(
        "  void old(String s) {\n    s.trim();",
        "  @Deprecated\n  void old(long l) {\n    l--;",
    );
    let worded = java(
        "  void old(String",
        "  @Deprecated(since = \"1\")\n  void old(String",
    );
    let reworded = java(
        "  void old(String",
        "  // why\n  @Deprecated(since = \"2\")\n  void old(String",
    );
    // overloads told apart by a parameter's annotation alone, and by nothing but the leading one
    const PARAMETER: &str = "class R {\n  void old(@A int a) {\n    a++;\n  }\n  void old(@B int a) {\n    a--;\n  }\n}\n";
    let parameter = PARAMETER.replace("  void old(@B", "  @Deprecated\n  void old(@B");
    const LEADING: &str = "class R {\n  @A void old(int a) {\n    a++;\n  }\n  @B void old(int a) {\n    a--;\n  }\n}\n";
    let leading = LEADING.replace("  @B void", "  @Deprecated\n  @B void");
    // of a declaration without a body the index keeps the first line: these two begin alike and are two
    const CUT: &str =
        "abstract class R {\n  abstract void old(int a);\n  abstract void old(\n    long b);\n}\n";
    let cut = CUT.replace(
        "  abstract void old(\n    long b",
        "  @Deprecated abstract void old(\n    String c",
    );
    // two equal functions and then three: which one is new cannot be told
    const EQUAL: &str = "export function t(n: number): number {\n  if (n) {\n    function h(): number {\n      return 1;\n    }\n    return h();\n  } else {\n    function h(): number {\n      return 1;\n    }\n    return h();\n  }\n}\n";
    let equal = EQUAL.replace(
        "  } else {\n",
        "  } else if (n === 0) {\n    function h(): number {\n      return 1;\n    }\n    return h();\n  } else {\n    /** @deprecated */\n",
    );
    // the index keeps 200 characters of a signature: these end before the parameters
    let long = |more: &str| {
        format!("class R {{\n  void old(int a) {{\n    a++;\n  }}\n{more}}}\n")
            .replace("BOUND", &"Bound".repeat(45))
    };
    let far = long("  <T extends BOUND> void old(T t) {\n    t.x();\n  }\n");
    let far_other = long(
        "  /** @deprecated */\n  <T extends BOUND> void old(T t, int n) {\n    t.y(n);\n  }\n",
    );
    const CS: &str = "class C {\n  public void Old(int a) {\n    a++;\n  }\n  public void Old(string s) {\n    s.Trim();\n  }\n}\n";
    let cs = CS.replace(
        "  public void Old(string",
        "  [Obsolete(\"x\")]\n  public void Old(string",
    );
    const TS: &str = "export class B {\n  n = 0;\n  get v(): number {\n    return this.n;\n  }\n  set v(n: number) {\n    this.n = n;\n  }\n}\n";
    let setter = TS.replace("  set v", "  /** @deprecated */\n  set v");
    const PY: &str = "class P:\n    @property\n    def v(self):\n        return 1\n\n    @v.setter\n    def v(self, n):\n        self.n = n\n";
    let py = PY.replace("    @v.setter", "    @deprecated(\"x\")\n    @v.setter");
    // two functions of one signature, both edited: which is which cannot be told
    const TWO: &str = "export function t(n: number): number {\n  if (n) {\n    function h(): number {\n      return 1;\n    }\n    return h();\n  } else {\n    function h(): number {\n      return 2;\n    }\n    return h();\n  }\n}\n";
    let two = TWO
        .replace("return 1", "return 3")
        .replace("return 2", "return 4")
        .replace("else {\n", "else {\n    /** @deprecated */\n");
    const NEWLY: &str = "is newly marked deprecated and stays";
    const ADDED: &str = "is added already marked deprecated";
    const UNKNOWN: &str = "is marked deprecated";
    // label, file, old and new text, target and what is said of it
    type Marked<'a> = (
        &'a str,
        &'a str,
        &'a str,
        &'a str,
        Option<(&'a str, &'a str)>,
    );
    let cases: &[Marked] = &[
        (
            "java",
            "R.java",
            JAVA,
            &marked,
            Some(("R.java:R.old@6", NEWLY)),
        ),
        ("reworded", "R.java", &worded, &reworded, None),
        (
            "parameter",
            "R.java",
            PARAMETER,
            &parameter,
            Some(("R.java:R.old@5", NEWLY)),
        ),
        (
            "leading",
            "R.java",
            LEADING,
            &leading,
            Some(("R.java:R.old@5", UNKNOWN)),
        ),
        (
            "cut",
            "R.java",
            CUT,
            &cut,
            Some(("R.java:R.old@3", UNKNOWN)),
        ),
        (
            "equal",
            "t.ts",
            EQUAL,
            &equal,
            Some(("t.ts:t.h@14", UNKNOWN)),
        ),
        (
            "far",
            "R.java",
            &far,
            &far_other,
            Some(("R.java:R.old@6", UNKNOWN)),
        ),
        ("csharp", "C.cs", CS, &cs, Some(("C.cs:C.Old@5", NEWLY))),
        (
            "above",
            "R.java",
            JAVA,
            &above,
            Some(("R.java:R.old", ADDED)),
        ),
        (
            "swapped",
            "R.java",
            JAVA,
            &other,
            Some(("R.java:R.old@5", UNKNOWN)),
        ),
        ("setter", "b.ts", TS, &setter, Some(("b.ts:B.v@7", NEWLY))),
        ("python", "p.py", PY, &py, Some(("p.py:P.v@8", NEWLY))),
        (
            "ambiguous",
            "t.ts",
            TWO,
            &two,
            Some(("t.ts:t.h@9", UNKNOWN)),
        ),
    ];
    let mut wrong: Vec<String> = Vec::new();
    for (label, file, old, new, want) in cases {
        let got = all(
            &format!("cr-same-{label}"),
            &[STRICT, PROJECT, (file, old)],
            &[(file, new)],
            "unneeded_compat_shim",
            &[],
        );
        let said: Vec<(String, bool)> = got
            .iter()
            .map(|c| {
                let unsure = c["uncertainty"]
                    .to_string()
                    .contains("whether it was marked before is not known");
                (c["subject"].as_str().unwrap().to_string(), unsure)
            })
            .collect();
        let want: Vec<(String, bool)> = want
            .iter()
            .map(|(target, said)| (format!("{target} {said}"), *said == UNKNOWN))
            .collect();
        if said != want {
            wrong.push(format!("{label}: {said:?}, not {want:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A marked member and a warning keep their place when the symbol around them only shifts or moves to another file.
#[test]
fn a_marker_or_warning_that_moves_with_one_of_several_symbols_is_not_new() {
    const TS: &str = "export class B {\n  n = 0;\n  get v(): number {\n    return this.n;\n  }\n  /** @deprecated */\n  set v(n: number) {\n    this.n = n;\n  }\n}\n";
    let moved = format!("export const first = 1;\n{TS}");
    const PY: &str = "import warnings\n\n\nclass P:\n    @property\n    def v(self):\n        return 1\n\n    @v.setter\n    def v(self, n):\n        warnings.warn(\"v is old\", DeprecationWarning)\n        self.n = n\n";
    let indented = PY
        .replace(
            "        warnings.warn",
            "        if n:\n            warnings.warn",
        )
        .replace("    @v.setter", "    # set\n    @v.setter");
    let mut wrong: Vec<String> = Vec::new();
    let away = format!("# moved\n{PY}");
    let cases: [(&str, Files, Files); 3] = [
        (
            "warning-moved",
            &[("p.py", PY)],
            &[("p.py", "x = 1\n"), ("q.py", &away)],
        ),
        (
            "moved",
            &[("src/a.ts", TS)],
            &[("src/a.ts", REST), ("src/b.ts", &moved)],
        ),
        ("indented", &[("p.py", PY)], &[("p.py", &indented)]),
    ];
    for (label, files, edits) in cases {
        let mut base = vec![STRICT, PROJECT];
        base.extend(files);
        let got = all(
            &format!("cr-stay-{label}"),
            &base,
            edits,
            "unneeded_compat_shim",
            &[],
        );
        if !got.is_empty() {
            wrong.push(format!("{label}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A line that names a deprecation may be a warning or only a string: nothing more is said of it.
#[test]
fn a_string_that_names_a_deprecation_is_not_called_a_warning() {
    let got = all(
        "cr-dep-string",
        &[STRICT, ("src/a.ts", REST)],
        &[(
            "src/a.ts",
            &format!("{REST}export const tag = \"@deprecated\";\n"),
        )],
        "unneeded_compat_shim",
        &[],
    );
    assert_eq!(got.len(), 1, "{got:?}");
    let said = got[0]["subject"].as_str().unwrap();
    assert!(
        said.contains("names a deprecation; what it deprecates, if anything, is not known")
            && !said.contains("warning"),
        "{said}"
    );
}

const PAIR: &str = "export class Box {\n  run(n: number): number {\n    return n + 1;\n  }\n  static run(n: string): number {\n    return n.length;\n  }\n}\n";

/// A callee, a caller and what is nested in a callee are the same before and after the change when only their line
/// differs, and only then.
#[test]
fn a_shift_alone_neither_hides_nor_makes_a_claim_about_calls() {
    const NOTE: &str = "// a line above\n";
    const NESTED: &str = "export function price(n: number): number {\n  if (n > 1) {\n    function h(): number {\n      return 1;\n    }\n    return h();\n  } else {\n    function h(): number {\n      return 2;\n    }\n    return h();\n  }\n}\n";
    const ROUTES: &str = "export function price(n: any): number {\n  n.get(\"/a\", (q: any, r: any) => {\n    r.send(1);\n  });\n  n.get(\"/b\", (q: any, r: any) => {\n    r.send(2);\n  });\n  return 1;\n}\n";
    let shifted = |t: &str| format!("{NOTE}{t}");
    let (nested, routes) = (shifted(NESTED), shifted(ROUTES));
    let nested_changed = shifted(&NESTED.replace("return 2", "return 3"));
    // each function is what it was, but the two branches are not
    let nested_swapped = shifted(
        &NESTED
            .replace("return 1;", "return 0;")
            .replace("return 2;", "return 1;")
            .replace("return 0;", "return 2;"),
    );
    let routes_changed = shifted(&ROUTES.replace("send(2)", "send(3)"));
    let call = |name: &str, guard: bool| {
        guarded(name, "./price", guard).replace("price(n)", "price(n as any)")
    };
    let calls_box = |name: &str, guard: bool| {
        guarded(name, "./price", guard)
            .replace("{ price }", "{ Box }")
            .replace("price(n)", "Box.run(String(n))")
    };
    let moved = shifted(PAIR);
    let mut wrong: Vec<String> = Vec::new();
    type Of<'a> = &'a dyn Fn(&str, bool) -> String;
    let cases: &[(&str, Of, &str, &str, usize)] = &[
        ("nested", &call, NESTED, &nested, 1),
        ("nested-changed", &call, NESTED, &nested_changed, 0),
        ("nested-swapped", &call, NESTED, &nested_swapped, 0),
        ("callbacks", &call, ROUTES, &routes, 1),
        ("callback-changed", &call, ROUTES, &routes_changed, 0),
        ("callee", &calls_box, PAIR, &moved, 1),
    ];
    for (label, of, old, new, found) in cases {
        let (a, b, a2, b2) = (of("a", false), of("b", false), of("a", true), of("b", true));
        let got = all(
            &format!("cr-shift-{label}"),
            &[
                STRICT,
                ("src/price.ts", old),
                ("src/a.ts", &a),
                ("src/b.ts", &b),
            ],
            &[("src/price.ts", new), ("src/a.ts", &a2), ("src/b.ts", &b2)],
            "change_shape",
            &[],
        );
        if got.len() != *found {
            wrong.push(format!("{label}: {} for {found}", got.len()));
        }
    }
    // callers that share a name
    let users = |guard: &str| {
        format!(
            "import {{ price }} from \"./price\";\nexport class U {{\n  go(n: number): number {{\n{guard}    return price(n);\n  }}\n  static go(n: string): number {{\n{guard}    return price(n.length);\n  }}\n}}\n"
        )
    };
    let got = all(
        "cr-shift-callers",
        &[
            STRICT,
            ("src/price.ts", BARE_PRICE),
            ("src/u.ts", &users("")),
        ],
        &[("src/u.ts", &users("    if (!n) return 0;\n"))],
        "change_shape",
        &[],
    );
    let callers: Vec<&Value> = got
        .iter()
        .map(|c| &c["facts"]["changed callers with a guard line"])
        .collect();
    if callers != [&serde_json::json!(2)] {
        wrong.push(format!("callers: {callers:?}"));
    }
    // a layer over a callee that shifted
    let main = |body: &str| format!("import {{ Box }} from \"./price\";\n{body}");
    let got = all(
        "cr-shift-layer",
        &[
            STRICT,
            ("src/price.ts", PAIR),
            (
                "src/m.ts",
                &main("export function main(): number {\n  return Box.run(\"a\");\n}\n"),
            ),
        ],
        &[
            ("src/price.ts", &moved),
            (
                "src/m.ts",
                &main(
                    "export function logged(s: string): number {\n  return Box.run(s);\n}\nexport function main(): number {\n  return logged(\"a\");\n}\n",
                ),
            ),
        ],
        "accommodation_layer_workaround",
        &[],
    );
    let layers: Vec<bool> = got
        .iter()
        .map(|c| {
            c["subject"]
                .as_str()
                .unwrap()
                .contains("src/price.ts:Box.run@6")
        })
        .collect();
    if layers != [true] {
        wrong.push(format!("layer: {got:?}"));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

const BARE_PRICE: &str = "export function price(n: number): number {\n  return n * 2;\n}\n";

/// A symbol that only shifted, or is now of another kind, is not added; one inserted above the others of its name is, and
/// not one of those; where one of a name goes and another comes, neither is said to be new and the report counts them.
#[test]
fn only_a_symbol_that_was_not_there_counts_as_added() {
    const TWICE: &str = "export class Box {\n  run(n: number): number {\n    return n + 1;\n  }\n  runV2(n: number): number {\n    return n + 2;\n  }\n  static runV2(n: string): number {\n    return n.length;\n  }\n  retry(n: number): number {\n    return n + 3;\n  }\n  static retry(n: string): number {\n    return n.length + 1;\n  }\n}\n";
    let shifted = format!("// a line above\n{TWICE}");
    const ONE: &str = "export class Box {\n  run(n: number): number {\n    return n + 1;\n  }\n  runV2(n: number): number {\n    return n + 2;\n  }\n}\n";
    let above = ONE.replace(
        "  runV2(",
        "  static runV2(n: string): number {\n    return n.length;\n  }\n  runV2(",
    );
    let swapped = above.replace(
        "n: string): number {\n    return n.length",
        "n: boolean): number {\n    return n ? 1 : 2",
    );
    const FUNCTION: &str = "export function run(n: number): number {\n  return n;\n}\nexport function runV2(n: number): number {\n  return n + 1;\n}\n";
    const CONST: &str = "export function run(n: number): number {\n  return n;\n}\nexport const runV2 = (n: number): number => n + 1;\n";
    const FIELD: &str = "export class Box {\n  run = 1;\n  runV2 = 2;\n}\n";
    const GETTER: &str =
        "export class Box {\n  run = 1;\n  get runV2(): number {\n    return 2;\n  }\n}\n";
    // which h was edited cannot be told, so nothing is known of the function in it either
    const INNER: &str = "export function t(n: number): number {\n  if (n) {\n    function h(): number {\n      return 1;\n    }\n    return h();\n  } else {\n    function h(): number {\n      function retry(): number {\n        return 5;\n      }\n      return retry();\n    }\n    return h();\n  }\n}\n";
    let inner = INNER.replace("return retry();", "return retry() + 1;");
    let none: &[&str] = &[];
    // label, old and new text, targets of the candidates, symbols the report could not match
    let cases = [
        ("shift", TWICE, shifted.as_str(), none, none),
        ("above", ONE, &above, &["src/a.ts:Box.runV2"], none),
        ("swapped", &above, &swapped, none, &["src/a.ts:Box.runV2"]),
        (
            "inner",
            INNER,
            &inner,
            none,
            &["src/a.ts:t.h@8", "src/a.ts:t.h@8.retry"],
        ),
        ("function-const", FUNCTION, CONST, none, none),
        ("const-function", CONST, FUNCTION, none, none),
        ("field-getter", FIELD, GETTER, none, none),
        ("getter-field", GETTER, FIELD, none, none),
    ];
    let mut wrong: Vec<String> = Vec::new();
    for (label, old, new, targets, unmatched) in cases {
        let data = whole(
            &format!("cr-added-{label}"),
            &[STRICT, ("src/a.ts", old)],
            &[("src/a.ts", new)],
            &[],
        );
        let got: Vec<&str> = data["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["target"].as_str().unwrap())
            .collect();
        if got != targets {
            wrong.push(format!("{label}: {got:?}, not {targets:?}"));
        }
        let said: Vec<&str> = data["omissions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o.as_str().filter(|o| o.contains("could not be matched")))
            .collect();
        let right = match unmatched {
            [] => said.is_empty(),
            _ => {
                said.len() == 1
                    && said[0].starts_with(&format!("{} symbol(s)", unmatched.len()))
                    && unmatched.iter().all(|u| said[0].contains(u))
            }
        };
        if !right {
            wrong.push(format!("{label}: said {said:?}, unmatched {unmatched:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Callbacks are named for their line. An edited one is the same when it alone holds its registration before and after
/// the change; without that only an equal text says so, and where text and registration disagree nothing is known.
#[test]
fn an_edited_callback_is_known_by_its_registration_alone() {
    let routes = |note: &str, handlers: &[(&str, &str)]| {
        let mut s = format!(
            "import express from \"express\";\nimport {{ price }} from \"./price\";\n{note}const app = express();\n"
        );
        for (path, bodies) in handlers {
            s += &format!("app.get(\"{path}\"");
            for body in bodies.split('|') {
                s += &format!(", (q: any, r: any) => {{\n{body}}}");
            }
            s += ");\n";
        }
        s
    };
    const SEND: &str = "  r.send(price(q.n));\n";
    const OTHER: &str = "  r.send(price(q.n) + 1);\n";
    const GUARDED: &str = "  if (!q.n) return;\n  r.send(price(q.n));\n";
    const NOTE: &str = "// a line above\n";
    let plain = routes("", &[("/a", SEND), ("/b", SEND)]);
    let both = routes(NOTE, &[("/a", GUARDED), ("/b", GUARDED)]);
    let second = routes(NOTE, &[("/a", SEND), ("/b", GUARDED)]);
    let another = routes("", &[("/a", GUARDED), ("/c", GUARDED)]);
    let chain = routes("", &[("/a", &format!("{OTHER}|{SEND}"))]);
    let chain_edited = routes("", &[("/a", &format!("{OTHER}|{GUARDED}"))]);
    let mixed = routes("", &[("/a", SEND), ("/b", GUARDED)]);
    let swapped = routes("", &[("/a", GUARDED), ("/b", SEND)]);
    let unknown = |t: String| t.replace("const app = express();", "const app: any = {};");
    let bare = unknown(routes("", &[("/a", SEND)]));
    let bare_edited = unknown(routes("", &[("/a", GUARDED)]));
    let twice = routes("", &[("/a", &format!("{SEND}|{SEND}"))]);
    let thrice = routes("", &[("/a", &format!("{SEND}|{SEND}|{SEND}"))]);
    // label, old and new text, whether a caller in another file is edited too, changed callers, callbacks not matched
    let cases = [
        ("both", &plain, &both, false, Some(2), 0),
        ("second", &plain, &second, true, Some(2), 0),
        ("another", &plain, &another, false, None, 1),
        ("chain", &chain, &chain_edited, true, None, 1),
        ("unregistered", &bare, &bare_edited, true, None, 1),
        ("number", &twice, &thrice, true, None, 3),
        ("swapped", &mixed, &swapped, true, None, 2),
    ];
    let mut wrong: Vec<String> = Vec::new();
    for (label, old, new, more, callers, unmatched) in cases {
        let (b, b2) = (
            guarded("b", "./price", false),
            guarded("b", "./price", more),
        );
        let data = whole(
            &format!("cr-route-{label}"),
            &[
                STRICT,
                ("src/price.ts", BARE_PRICE),
                ("src/r.ts", old),
                ("src/b.ts", &b),
            ],
            &[("src/r.ts", new), ("src/b.ts", &b2)],
            &[],
        );
        let got: Vec<u64> = data["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["check"] == "change_shape")
            .map(|c| {
                c["facts"]["changed callers with a guard line"]
                    .as_u64()
                    .unwrap()
            })
            .collect();
        if got != callers.into_iter().collect::<Vec<u64>>() {
            wrong.push(format!("{label}: {got:?} changed callers, not {callers:?}"));
        }
        let said: Vec<&str> = data["omissions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o.as_str().filter(|o| o.contains("could not be matched")))
            .collect();
        let right = match unmatched {
            0 => said.is_empty(),
            n => said.len() == 1 && said[0].starts_with(&format!("{n} symbol(s)")),
        };
        if !right {
            wrong.push(format!("{label}: said {said:?}, unmatched {unmatched}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Of several symbols of one name the one of a kind is known by it, also when it was edited.
#[test]
fn an_edited_interface_beside_a_constant_of_its_name_is_not_added() {
    const OLD_PORT: &str =
        "export const Port = 1;\nexport interface Port {\n  find(id: string): string;\n}\n";
    let new = format!(
        "// a line above\n{}",
        OLD_PORT.replace("find(id: string)", "find(id: string, more: number)")
    );
    let data = whole(
        "cr-kind-beside",
        &[STRICT, ("src/a.ts", OLD_PORT)],
        &[("src/a.ts", &new)],
        &[],
    );
    assert_eq!(data["candidates"], serde_json::json!([]), "{data}");
    assert!(
        !data["omissions"]
            .to_string()
            .contains("could not be matched"),
        "{data}"
    );
}

/// A new symbol is not compared with one of its name and text that could not be matched where it was: it may be a copy.
#[test]
fn a_symbol_that_could_not_be_matched_says_nothing_of_a_new_one() {
    const TWO: &str = "export function t(n: number): number {\n  if (n) {\n    function h(): number {\n      return 1;\n    }\n    return h();\n  } else {\n    function h(): number {\n      return 2;\n    }\n    return h();\n  }\n}\n";
    let edited = TWO
        .replace("return 1", "return 3")
        .replace("return 2", "return 4");
    let copy = TWO.replace("else {\n", "else {\n    /** @deprecated */\n");
    let got = all(
        "cr-dep-copy",
        &[STRICT, ("src/a.ts", TWO)],
        &[("src/a.ts", &edited), ("src/b.ts", &copy)],
        "unneeded_compat_shim",
        &[],
    );
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0]["subject"], "src/b.ts:t.h@9 is marked deprecated");
    assert!(
        got[0]["uncertainty"]
            .to_string()
            .contains("whether it was marked before is not known"),
        "{}",
        got[0]
    );
}

/// A method written outside its type (Go, Rust, C++) is the same symbol when only the type moves to or from another file.
#[test]
fn a_method_is_not_new_because_its_type_moved() {
    struct Lang {
        name: &'static str,
        project: (&'static str, &'static str),
        /// The file of the methods and the other one, each with what always stands in it.
        methods: (&'static str, &'static str),
        other: (&'static str, &'static str),
        ty: &'static str,
        get: &'static str,
        next: &'static str,
        /// The target of the successor.
        added: &'static str,
        /// A file with two callers, GUARD standing for a line of each.
        callers: (&'static str, &'static str),
        guard: &'static str,
    }
    let langs = [
        Lang {
            name: "go",
            project: ("go.mod", "module example.com/p\n\ngo 1.22\n"),
            methods: ("a.go", "package p\n\n"),
            other: ("b.go", "package p\n\n"),
            ty: "type Mem struct {\n\tn int\n}\n\n",
            get: "func (m *Mem) Get(n int) int {\n\treturn n\n}\n\n",
            next: "func (m *Mem) GetV2(n int) int {\n\treturn n + 1\n}\n",
            added: "a.go:Mem.GetV2",
            callers: (
                "c.go",
                "package p\n\nfunc one(m *Mem, n int) int {\nGUARD\treturn m.Get(n)\n}\n\nfunc two(m *Mem, n int) int {\nGUARD\treturn m.Get(n) + 1\n}\n",
            ),
            guard: "\tif n < 0 {\n\t\treturn 0\n\t}\n",
        },
        Lang {
            name: "rust",
            project: ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
            methods: ("src/a.rs", "use crate::b::*;\n\n"),
            other: ("src/b.rs", "use crate::a::*;\n\n"),
            ty: "pub struct Mem {\n    pub n: i32,\n}\n\n",
            get: "impl Mem {\n    pub fn get(&self, n: i32) -> i32 {\n        n\n    }\n}\n\n",
            next: "impl Mem {\n    pub fn get_v2(&self, n: i32) -> i32 {\n        n + 1\n    }\n}\n",
            added: "src/a.rs:Mem.get_v2",
            callers: (
                "src/c.rs",
                "use crate::a::*;\nuse crate::b::*;\n\nimpl Mem {\n    pub fn one(&self, n: i32) -> i32 {\nGUARD        self.get(n)\n    }\n    pub fn two(&self, n: i32) -> i32 {\nGUARD        self.get(n) + 1\n    }\n}\n",
            ),
            // with a parameter of the type the index loses the call when the type leaves the file
            guard: "        if n < 0 {\n            return 0;\n        }\n",
        },
        Lang {
            name: "cpp",
            project: ("README", "p\n"),
            methods: ("a.hpp", "#pragma once\n#include \"b.hpp\"\n\n"),
            other: ("b.hpp", "#pragma once\n\n"),
            ty: "class Mem {\npublic:\n  int n;\n  int Get(int n);\n  int GetV2(int n);\n};\n\n",
            get: "int Mem::Get(int n) {\n  return n;\n}\n\n",
            next: "int Mem::GetV2(int n) {\n  return n + 1;\n}\n",
            added: "a.hpp:Mem.GetV2",
            callers: (
                "c.cpp",
                "#include \"a.hpp\"\n\nint one(Mem& m, int n) {\nGUARD  return m.Get(n);\n}\n\nint two(Mem& m, int n) {\nGUARD  return m.Get(n) + 1;\n}\n",
            ),
            guard: "  if (n < 0) {\n    return 0;\n  }\n",
        },
    ];
    let mut wrong: Vec<String> = Vec::new();
    for l in &langs {
        let both = format!("{}{}", l.get, l.next);
        let here = |ty: &str, body: &str| format!("{}{ty}{body}", l.methods.1);
        let there = |ty: &str| format!("{}{ty}", l.other.1);
        let calls = |guard: &str| l.callers.1.replace("GUARD", guard);
        // label, type beside the methods before and after, methods before, whether the callers gain a guard, what is said
        let cases = [
            ("out", true, false, both.as_str(), false),
            ("in", false, true, &both, false),
            ("out-shape", true, false, &both, true),
            ("in-shape", false, true, &both, true),
            ("out-added", true, false, l.get, false),
            ("in-added", false, true, l.get, false),
            ("still-shape", true, true, &both, true),
        ];
        for (label, before, after, old, guarded) in cases {
            let ty = |beside: bool| if beside { (l.ty, "") } else { ("", l.ty) };
            let ((a, b), (a2, b2)) = (ty(before), ty(after));
            let (a, b) = (here(a, old), there(b));
            let (a2, b2) = (here(a2, &both), there(b2));
            let (c, c2) = (calls(""), calls(if guarded { l.guard } else { "" }));
            let data = whole(
                &format!("cr-type-{}-{label}", l.name),
                &[
                    l.project,
                    (l.methods.0, &a),
                    (l.other.0, &b),
                    (l.callers.0, &c),
                ],
                &[(l.methods.0, &a2), (l.other.0, &b2), (l.callers.0, &c2)],
                &[],
            );
            let got: Vec<(&str, &str)> = data["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| (c["check"].as_str().unwrap(), c["target"].as_str().unwrap()))
                .collect();
            let get = l.added.trim_end_matches("V2").trim_end_matches("_v2");
            let mut want: Vec<(&str, &str)> = Vec::new();
            if guarded {
                want.push(("change_shape", get));
            }
            if old != both {
                want.push(("half_migrated_intermediate_state", l.added));
            }
            if got != want {
                wrong.push(format!("{} {label}: {got:?}, not {want:?}", l.name));
            }
            let said = data["omissions"].to_string();
            if said.contains("could not be matched") {
                wrong.push(format!("{} {label}: {said}", l.name));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// What holds a symbol may itself come or go around it: the symbol keeps its name and is the same.
#[test]
fn a_symbol_is_not_new_because_what_holds_it_changed() {
    const INSIDE: &str = "class Mem {\npublic:\n  int Get(int n) {\n    return n;\n  }\n  int GetV2(int n) {\n    return n + 1;\n  }\n};\n";
    const OUTSIDE: &str = "class Mem {\npublic:\n  int Get(int n) {\n    return n;\n  }\n  int GetV2(int n);\n};\n\nint Mem::GetV2(int n) {\n  return n + 1;\n}\n";
    const OBJECT: &str = "export function f(n: number): number {\n  const o = {\n    run(n: number): number {\n      return n;\n    },\n    runV2(n: number): number {\n      return n + 1;\n    },\n  };\n  return o.run(n);\n}\n";
    const CLASS: &str = "export function f(n: number): number {\n  const O = 1;\n  const o = class {\n    run(n: number): number {\n      return n;\n    }\n    runV2(n: number): number {\n      return n + 1;\n    }\n  };\n  return new o().run(n) + O;\n}\n";
    const TYPES: &str = "#[cfg(unix)]\npub struct Mem {\n    pub n: i32,\n}\n#[cfg(windows)]\npub struct Mem {\n    pub n: i64,\n}\nimpl Mem {\n    pub fn get(&self) -> i32 {\n        1\n    }\n    pub fn get_v2(&self) -> i32 {\n        2\n    }\n}\n";
    let one_type = TYPES.replace("#[cfg(unix)]\npub struct Mem {\n    pub n: i32,\n}\n", "");
    // both classes are edited and one body leaves: which class it stood in cannot be told, but it is not new
    let twice = |more: &str| {
        let one = INSIDE.replace("  int Get", &format!("  int a{more};\n  int Get"));
        format!("#if A\n{one}#else\n{one}#endif\n")
    };
    let (twice_in, twice_out) = (
        twice(""),
        twice("b").replace(
            "  int GetV2(int n) {\n    return n + 1;\n  }\n",
            "  int GetV2(int n);\n",
        ) + "int Mem::GetV2(int n) {\n  return n + 1;\n}\n",
    );
    let cases = [
        ("body-out", "m.cpp", INSIDE, OUTSIDE),
        ("body-in", "m.cpp", OUTSIDE, INSIDE),
        ("object-class", "m.ts", OBJECT, CLASS),
        ("class-object", "m.ts", CLASS, OBJECT),
        ("type-goes", "m.rs", TYPES, &one_type),
        ("type-comes", "m.rs", &one_type, TYPES),
    ];
    let mut wrong: Vec<String> = Vec::new();
    for (label, file, old, new) in cases {
        let data = whole(
            &format!("cr-holder-{label}"),
            &[STRICT, (file, old)],
            &[(file, new)],
            &[],
        );
        let got: Vec<&str> = data["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["subject"].as_str().unwrap())
            .collect();
        if !got.is_empty()
            || data["omissions"]
                .to_string()
                .contains("could not be matched")
        {
            wrong.push(format!("{label}: {got:?} {}", data["omissions"]));
        }
    }
    let data = whole(
        "cr-holder-twice",
        &[STRICT, ("m.cpp", &twice_in)],
        &[("m.cpp", &twice_out)],
        &[],
    );
    if data["candidates"] != serde_json::json!([])
        || !data["omissions"]
            .to_string()
            .contains("could not be matched")
    {
        wrong.push(format!("twice: {data}"));
    }
    // of two functions of one name each keeps its own: one that leaves the first and comes to the second is new there
    const APART: &str = "export function t(n: number): number {\n  if (n) {\n    function h(): number {\n      function run(): number {\n        return 5;\n      }\n      function runV2(): number {\n        return 6;\n      }\n      return run() + runV2();\n    }\n    return h();\n  } else {\n    function h(a?: number): number {\n      return 2;\n    }\n    return h();\n  }\n}\n";
    const RUN_V2: &str = "      function runV2(): number {\n        return 6;\n      }\n";
    let moved = APART
        .replace(RUN_V2, "")
        .replace("run() + runV2()", "run()")
        .replace(
            "      return 2;\n",
            &format!("{RUN_V2}      return runV2();\n"),
        );
    let data = whole(
        "cr-holder-apart",
        &[STRICT, ("m.ts", APART)],
        &[("m.ts", &moved)],
        &[],
    );
    let got: Vec<&str> = data["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["check"].as_str().unwrap())
        .collect();
    if got != ["half_migrated_intermediate_state"] {
        wrong.push(format!("apart: {data}"));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
