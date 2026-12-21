//! Opt-in local telemetry through the binary: nothing is made when it is off, a project cannot turn it on, a record
//! holds no argument, path, query or source, and a locked database never changes a command's output or exit code.

mod support;

use std::path::Path;

use serde_json::json;
use skim::tmpdir::TmpDir;
use support::{Fixture, Mcp, skim_env, write_file};

const CANARY: &str = "CanaryZq7xSecret";

/// Every file under dir, recursively, as bytes.
fn all_bytes(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(all_bytes(&p));
        } else {
            out.push((p.display().to_string(), std::fs::read(&p).unwrap()));
        }
    }
    out
}

fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// The commands of a session: a read with a target, a search, a failing target, a usage error and a check.
fn session(root: &Path, env: &[(&str, &str)]) -> Vec<(i32, String)> {
    [
        vec!["show", "src/canary.ts:CanaryZq7xSecret"],
        vec!["discover", CANARY],
        vec!["show", "src/CanaryZq7xSecret-missing.ts"],
        vec!["explore", "--depth", CANARY],
        vec!["check"],
    ]
    .iter()
    .map(|a| {
        let r = skim_env(root, a, env);
        (r.code, r.stdout)
    })
    .collect()
}

#[test]
fn off_makes_nothing_and_on_records_metadata_only_with_the_same_output() {
    let fx = Fixture::new("app");
    write_file(
        &fx.root,
        "src/canary.ts",
        &format!("export function {CANARY}() {{ return \"{CANARY}\"; }}\n"),
    );
    let home = TmpDir::canonical("tel-bin-home");
    let state = home.join("state");
    let env = [("XDG_STATE_HOME", state.to_str().unwrap())];
    let off = session(&fx.root, &env);
    assert!(!state.exists(), "telemetry off made {}", state.display());
    let r = skim_env(&fx.root, &["telemetry"], &env);
    assert_eq!(
        (r.code, r.stdout.lines().next()),
        (0, Some("# telemetry: off (0 records)"))
    );
    assert!(!state.exists());

    let r = skim_env(&fx.root, &["telemetry", "on"], &env);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let on = session(&fx.root, &env);
    assert_eq!(on, off, "telemetry changed a command's output or exit code");
    let mut mcp = Mcp::start_env(&fx.root, &[], &env);
    mcp.initialize();
    assert!(!Mcp::is_error(&mcp.call(
        "skim_show",
        json!({"targets": format!("src/canary.ts:{CANARY}")})
    )));
    mcp.call("skim_discover", json!({"query": CANARY}));
    assert!(Mcp::is_error(&mcp.call(
        "skim_show",
        json!({"targets": format!("src/{CANARY}-missing.ts")})
    )));
    assert_eq!(mcp.finish(), 0);

    let r = skim_env(&fx.root, &["telemetry", "--json"], &env);
    let v: serde_json::Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["data"]["records"], 8, "{}", r.stdout);
    let commands: Vec<String> = v["data"]["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            format!(
                "{} {} {}/{}",
                c["surface"].as_str().unwrap(),
                c["command"].as_str().unwrap(),
                c["ok"],
                c["count"]
            )
        })
        .collect();
    assert_eq!(
        commands,
        [
            "cli show 1/2",
            "mcp skim_show 1/2",
            "cli check 1/1",
            "cli discover 1/1",
            "cli explore 0/1",
            "mcp skim_discover 1/1"
        ]
    );
    // no file under the state directory holds the canary, the project path or its name
    let name = fx.root.file_name().unwrap().to_str().unwrap();
    for (file, bytes) in all_bytes(&state) {
        for needle in [CANARY, fx.path(), name, "canary.ts"] {
            assert!(!contains(&bytes, needle), "{file} holds {needle}");
        }
    }

    let r = skim_env(&fx.root, &["telemetry", "off"], &env);
    assert_eq!(r.code, 0);
    let db = state.join("skim/telemetry.db");
    let before = std::fs::read(&db).unwrap();
    session(&fx.root, &env);
    assert_eq!(std::fs::read(&db).unwrap(), before, "telemetry off wrote");
    let r = skim_env(&fx.root, &["telemetry", "clear"], &env);
    assert_eq!(r.code, 0);
    assert!(!db.exists());
}

#[test]
fn a_project_cannot_turn_telemetry_on() {
    let fx = Fixture::new("app");
    // state inside the project (as an .envrc could set it): on is refused and nothing is recorded there
    let inner = fx.root.join(".state");
    let env = [("XDG_STATE_HOME", inner.to_str().unwrap())];
    let r = skim_env(&fx.root, &["telemetry", "on"], &env);
    assert_eq!(r.code, 2, "{}", r.stdout);
    assert!(
        r.stderr.contains("a project cannot hold consent"),
        "{}",
        r.stderr
    );
    assert!(!inner.exists());
    // a consent the project ships there is not honored either
    let home = TmpDir::canonical("tel-bin-ship");
    let outside = home.join("state");
    let out_env = [("XDG_STATE_HOME", outside.to_str().unwrap())];
    let other = home.join("other-project");
    std::fs::create_dir_all(&other).unwrap();
    assert_eq!(skim_env(&other, &["telemetry", "on"], &out_env).code, 0);
    std::fs::create_dir_all(inner.join("skim")).unwrap();
    std::fs::copy(outside.join("skim/consent"), inner.join("skim/consent")).unwrap();
    assert_eq!(skim_env(&fx.root, &["explore"], &env).code, 0);
    assert!(!inner.join("skim/telemetry.db").exists());
    let r = skim_env(&fx.root, &["telemetry"], &env);
    assert!(
        r.stdout
            .contains("state: off: the telemetry directory is inside this project"),
        "{}",
        r.stdout
    );
}

#[test]
fn a_locked_or_damaged_database_changes_no_result() {
    let fx = Fixture::new("app");
    let home = TmpDir::canonical("tel-bin-lock");
    let state = home.join("state");
    let env = [("XDG_STATE_HOME", state.to_str().unwrap())];
    let off = session(
        &fx.root,
        &[("XDG_STATE_HOME", home.join("none").to_str().unwrap())],
    );
    assert_eq!(skim_env(&fx.root, &["telemetry", "on"], &env).code, 0);
    session(&fx.root, &env);
    let db = state.join("skim/telemetry.db");
    let holder = rusqlite::Connection::open(&db).unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
    assert_eq!(session(&fx.root, &env), off);
    holder.execute_batch("ROLLBACK").unwrap();
    drop(holder);
    std::fs::write(&db, b"damaged beyond any sqlite header, on purpose").unwrap();
    assert_eq!(session(&fx.root, &env), off);
    let r = skim_env(&fx.root, &["telemetry"], &env);
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert_eq!(skim_env(&fx.root, &["telemetry", "clear"], &env).code, 0);
}
