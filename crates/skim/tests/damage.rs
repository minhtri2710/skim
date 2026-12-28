//! A damaged index is rebuilt by the command that meets it, one that may not be skim's is left alone, and a second
//! writer waits for the first.

mod support;

use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use support::{Fixture, Mcp, Run, skim};

const REBUILT: &str = "the index is damaged and is rebuilt";

fn index_of(root: &Path) -> PathBuf {
    root.join(".skim/skim.db")
}

/// Overwrites the first page of a table of a database nobody has open: the file opens, and damage shows at the first
/// read of that table.
fn damage_table(file: &Path, table: &str) {
    let page: u64 = {
        let db = rusqlite::Connection::open(file).unwrap();
        db.query_row(
            "SELECT rootpage FROM sqlite_master WHERE name = ?1",
            [table],
            |r| r.get::<_, i64>(0),
        )
        .unwrap() as u64
    };
    let mut f = std::fs::File::options().write(true).open(file).unwrap();
    f.seek(SeekFrom::Start((page - 1) * 4096)).unwrap();
    f.write_all(&[0xa5; 4096]).unwrap();
}

/// Cuts the file one page after the last page of its list of tables, so the list is whole and most rows are gone.
fn cut_rows(file: &Path) {
    let last: u64 = {
        let db = rusqlite::Connection::open(file).unwrap();
        db.query_row(
            "SELECT max(pageno) FROM dbstat WHERE name = 'sqlite_schema'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap() as u64
    };
    let len = std::fs::metadata(file).unwrap().len();
    assert!((last + 1) * 4096 < len);
    let f = std::fs::File::options().write(true).open(file).unwrap();
    f.set_len((last + 1) * 4096).unwrap();
}

fn same(name: &str, got: &Run, want: &Run) {
    assert_eq!(
        (got.code, &got.stdout),
        (want.code, &want.stdout),
        "{name}: {}",
        got.stderr
    );
}

fn sound(root: &Path) {
    let db = rusqlite::Connection::open(index_of(root)).unwrap();
    let r: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(r, "ok");
}

#[test]
fn a_damaged_index_is_rebuilt_by_the_command_that_meets_it() {
    let fx = Fixture::new("app");
    fx.commit_all();
    for args in [&["overview"][..], &["check"], &["review"], &["surface"]] {
        let _ = std::fs::remove_dir_all(fx.root.join(".skim"));
        let fresh = skim(&fx.root, args);
        // files is read while refreshing, effects and findings only by the command itself
        for harm in ["cut", "files", "effects", "findings"] {
            if harm == "cut" {
                cut_rows(&index_of(&fx.root));
            } else {
                damage_table(&index_of(&fx.root), harm);
            }
            let name = format!("{args:?} {harm}");
            let r = skim(&fx.root, args);
            same(&name, &r, &fresh);
            assert!(
                r.stderr.matches(REBUILT).count() <= 1,
                "{name}: {}",
                r.stderr
            );
            // a command that never reads the damaged table leaves it to one that does
            if r.stderr.contains(REBUILT) {
                sound(&fx.root);
            } else {
                assert!(
                    matches!(harm, "effects" | "findings"),
                    "{name}: not noticed"
                );
                std::fs::remove_file(index_of(&fx.root)).unwrap();
                skim(&fx.root, args);
            }
            let again = skim(&fx.root, args);
            same(&name, &again, &fresh);
            assert!(!again.stderr.contains(REBUILT), "{name}: {}", again.stderr);
        }
    }
}

/// The tables SQLite keeps a search index in: damage there is told in words of its own ("vtable constructor failed").
const SEARCH_TABLES: [&str; 5] = ["_config", "_data", "_idx", "_content", "_docsize"];

#[test]
fn damage_in_a_search_index_is_repaired_before_and_after_an_edit() {
    let fx = Fixture::new("app");
    let probe = fx.root.join("src/probe.ts");
    for index in ["symbol_search", "symbol_text"] {
        for (round, end) in SEARCH_TABLES.iter().enumerate() {
            for edit in [false, true] {
                let table = format!("{index}{end}");
                skim(&fx.root, &["index"]);
                damage_table(&index_of(&fx.root), &table);
                if edit {
                    std::fs::write(&probe, format!("export function probe{round}() {{}}\n"))
                        .unwrap();
                }
                let r = skim(&fx.root, &["discover", "order"]);
                let again = skim(&fx.root, &["index"]);
                assert_eq!(again.code, 0, "{table}: {}", again.stderr);
                let lines = format!("{}{}", r.stderr, again.stderr);
                if *end == "_config" || edit {
                    assert_eq!(lines.matches(REBUILT).count(), 1, "{table} {edit}: {lines}");
                    sound(&fx.root);
                }
                let _ = std::fs::remove_dir_all(fx.root.join(".skim"));
                same(&table, &r, &skim(&fx.root, &["discover", "order"]));
            }
        }
    }
}

/// The advice to move the index away is for damage that SQLite reports again, never for an error that quotes the words.
#[test]
fn only_damage_that_comes_back_gets_the_advice_to_move_the_index() {
    const WORDS: &str = "database disk image is malformed";
    const ADVICE: &str = "is left as it is";
    let fx = Fixture::new("app");
    let file = format!("src/{WORDS}.ts");
    std::fs::write(fx.root.join(&file), "export const a = 1;\n").unwrap();
    skim(&fx.root, &["index"]);
    let missing = format!("{file}:nothing");
    for args in [
        ["show", WORDS],
        ["outline", WORDS],
        ["slice", WORDS],
        ["context", WORDS],
        ["slice", &missing],
    ] {
        let r = skim(&fx.root, &args);
        assert!(
            r.code != 0 && r.stderr.contains(WORDS),
            "{args:?}: {}",
            r.stderr
        );
        assert!(!r.stderr.contains(ADVICE), "{args:?}: {}", r.stderr);
    }
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    for target in [WORDS, &missing] {
        let a = mcp.call("skim_context", json!({"target": target}));
        assert!(Mcp::is_error(&a) && Mcp::text(&a).contains(WORDS), "{a}");
        assert!(!Mcp::text(&a).contains(ADVICE), "{a}");
    }
    assert_eq!(mcp.finish(), 0);
    let rules = fx.root.join(".skim-rules.yaml");
    let kept = std::fs::read(&rules).ok();
    std::fs::write(&rules, format!("{WORDS}: 1\n")).unwrap();
    let r = skim(&fx.root, &["overview"]);
    assert!(r.code != 0 && r.stderr.contains(WORDS), "{}", r.stderr);
    assert!(!r.stderr.contains(ADVICE), "{}", r.stderr);
    match kept {
        Some(text) => std::fs::write(&rules, text).unwrap(),
        None => std::fs::remove_file(&rules).unwrap(),
    }

    // an empty page of a table where one of an index belongs: SQLite's check passes it, a command does not
    skim(&fx.root, &["index"]);
    let db = rusqlite::Connection::open(index_of(&fx.root)).unwrap();
    db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    let page: u64 = db
        .query_row(
            "SELECT rootpage FROM sqlite_master WHERE name = 'findings_rule'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap() as u64;
    drop(db);
    let mut bytes = std::fs::read(index_of(&fx.root)).unwrap();
    let at = (page as usize - 1) * 4096;
    bytes[at..at + 4096].fill(0);
    bytes[at] = 0x0d;
    bytes[at + 5] = 0x10;
    std::fs::write(index_of(&fx.root), bytes).unwrap();
    std::fs::write(fx.root.join("src/probe.ts"), "export function probe() {}\n").unwrap();
    sound(&fx.root);
    let r = skim(&fx.root, &["overview"]);
    assert!(r.code == 1 && r.stderr.contains(ADVICE), "{}", r.stderr);
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let a = mcp.call("skim_discover", json!({"query": "order"}));
    assert!(Mcp::is_error(&a) && Mcp::text(&a).contains(ADVICE), "{a}");
    assert_eq!(mcp.finish(), 0);
}

/// Changed bytes that leave the structure of the file valid are no damage to SQLite.
#[test]
fn a_changed_text_that_cannot_be_read_names_what_to_move_away() {
    let fx = Fixture::new("app");
    skim(&fx.root, &["index"]);
    let db = rusqlite::Connection::open(index_of(&fx.root)).unwrap();
    db.execute_batch(
        "PRAGMA foreign_keys = OFF; UPDATE files SET path = CAST(x'ff' AS TEXT) WHERE rowid = (SELECT min(rowid) FROM files)",
    )
    .unwrap();
    drop(db);
    let r = skim(&fx.root, &["overview"]);
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert!(r.stderr.contains("move .skim/skim.db away"), "{}", r.stderr);
    std::fs::remove_dir_all(fx.root.join(".skim")).unwrap();
    assert_eq!(skim(&fx.root, &["overview"]).code, 0);
}

#[test]
fn a_file_that_may_not_be_ours_is_named_and_unchanged() {
    let fx = Fixture::new("app");
    std::fs::create_dir_all(fx.root.join(".skim")).unwrap();
    let file = index_of(&fx.root);
    let foreign = |ddl: &str| {
        let db = rusqlite::Connection::open(&file).unwrap();
        db.execute_batch(ddl).unwrap();
        db.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
             INSERT INTO files SELECT 'some/long/path/' || i FROM n;",
        )
        .unwrap();
        drop(db);
        damage_table(&file, "files");
    };
    let outside = fx.root.join("elsewhere.db");
    // an index of skim's whose list of tables holds a changed byte
    let changed_list = || {
        std::fs::remove_dir_all(fx.root.join(".skim")).unwrap();
        skim(&fx.root, &["index"]);
        let entry = b"CREATE TABLE check_cache (";
        let mut bytes = std::fs::read(&file).unwrap();
        for at in 0..bytes.len() - entry.len() {
            if bytes[at..].starts_with(entry) {
                bytes[at + 25] = b'%';
            }
        }
        std::fs::write(&file, bytes).unwrap();
    };
    type Make<'a> = &'a dyn Fn();
    let cases: [(&str, Make); 5] = [
        ("changed list of tables", &changed_list),
        ("text", &|| {
            std::fs::write(&file, "notes, not a database\n".repeat(400)).unwrap()
        }),
        ("damaged foreign database", &|| {
            foreign("CREATE TABLE files (path TEXT); CREATE TABLE orders (id TEXT);")
        }),
        ("damaged, with borrowed names", &|| {
            foreign(
                "CREATE TABLE files (path TEXT); CREATE TABLE symbols (id TEXT); CREATE TABLE edges (a TEXT); PRAGMA user_version = 1;",
            )
        }),
        ("link", &|| {
            std::fs::write(&outside, "kept").unwrap();
            std::os::unix::fs::symlink(&outside, &file).unwrap()
        }),
    ];
    for (name, make) in cases {
        let _ = std::fs::remove_file(&file);
        make();
        let before = std::fs::read(&file).unwrap();
        for args in [&["overview"][..], &["mcp"]] {
            let r = skim(&fx.root, args);
            assert_eq!(r.code, 1, "{name}: {}", r.stderr);
            assert!(
                r.stderr.contains(file.to_str().unwrap()) && r.stderr.contains("left as it is"),
                "{name}: {}",
                r.stderr
            );
            assert_eq!(std::fs::read(&file).unwrap(), before, "{name}");
        }
    }
}

#[test]
fn a_running_server_rebuilds_an_index_damaged_under_it() {
    let fx = Fixture::new("app");
    let mut mcp = Mcp::start(&fx.root);
    mcp.initialize();
    let ask = |mcp: &mut Mcp| {
        let a = mcp.call("skim_discover", json!({"query": "order"}));
        assert!(!Mcp::is_error(&a), "{a}");
        Mcp::text(&a)
    };
    let want = ask(&mut mcp);
    for table in ["files", "symbols", "entry_points"] {
        // the pages the server keeps are dropped when another connection commits
        let db = rusqlite::Connection::open(index_of(&fx.root)).unwrap();
        let on_disk = "PRAGMA wal_checkpoint(TRUNCATE)";
        db.execute_batch("INSERT INTO meta VALUES ('touched', '1') ON CONFLICT DO NOTHING; DELETE FROM meta WHERE key = 'touched';")
            .unwrap();
        db.query_row(on_disk, [], |_| Ok(())).unwrap();
        drop(db);
        damage_table(&index_of(&fx.root), table);
        for _ in 0..3 {
            assert_eq!(ask(&mut mcp), want, "{table}");
        }
        sound(&fx.root);
    }
    assert_eq!(mcp.finish(), 0);
}

/// A running server keeps the settings of a search index in memory: it answers right without meeting the damage, before
/// and after another process repairs it. A new server meets it.
#[test]
fn servers_get_over_lost_settings_of_a_search_index() {
    let fx = Fixture::new("app");
    let ask = |mcp: &mut Mcp| {
        let a = mcp.call("skim_discover", json!({"query": "order"}));
        assert!(!Mcp::is_error(&a), "{a}");
        Mcp::text(&a)
    };
    let mut running = Mcp::start(&fx.root);
    running.initialize();
    let probe = fx.root.join("src/probe.ts");
    for (round, table) in ["symbol_text_config", "symbol_search_config"]
        .iter()
        .enumerate()
    {
        for edit in [false, true] {
            ask(&mut running);
            damage_table(&index_of(&fx.root), table);
            if edit {
                std::fs::write(&probe, format!("export function probe{round}() {{}}\n")).unwrap();
            }
            let first = ask(&mut running);
            let mut new = Mcp::start(&fx.root);
            new.initialize();
            let got = ask(&mut new);
            assert_eq!(new.finish(), 0);
            sound(&fx.root);
            assert_eq!(first, got, "{table} {edit}");
            assert_eq!(ask(&mut running), got, "{table} {edit}");
            // as on an index made from nothing
            let fresh = Fixture::new("app");
            if edit || round > 0 {
                std::fs::copy(&probe, fresh.root.join("src/probe.ts")).unwrap();
            }
            let mut other = Mcp::start(&fresh.root);
            other.initialize();
            assert_eq!(ask(&mut other), got, "{table} {edit}");
            assert_eq!(other.finish(), 0);
        }
    }
    assert_eq!(running.finish(), 0);
}

#[test]
fn a_command_killed_while_it_rebuilds_leaves_a_right_answer_to_the_next() {
    let fx = Fixture::new("app");
    let want = skim(&fx.root, &["overview"]);
    for round in 0..24u64 {
        damage_table(&index_of(&fx.root), "files");
        let mut child = std::process::Command::new(support::BIN)
            .args(["overview", "--root", fx.path()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(20 * round));
        let _ = child.kill();
        child.wait().unwrap();
        same(
            &format!("round {round}"),
            &skim(&fx.root, &["overview"]),
            &want,
        );
        sound(&fx.root);
        let left: Vec<_> = std::fs::read_dir(fx.root.join(".skim"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".partial"))
            .collect();
        // a kill after the copy leaves the partial to the next repair, which the next round makes
        assert!(left.len() <= 3, "{left:?}");
    }
}

#[test]
fn commands_that_meet_a_damaged_index_together_rebuild_it_once() {
    let fx = Fixture::new("app");
    let want = skim(&fx.root, &["overview"]);
    for _ in 0..4 {
        damage_table(&index_of(&fx.root), "files");
        let runs: Vec<_> = (0..4)
            .map(|_| {
                let root = fx.root.clone();
                std::thread::spawn(move || skim(&root, &["overview"]))
            })
            .collect();
        let mut rebuilt = 0;
        for r in runs {
            let r = r.join().unwrap();
            same("together", &r, &want);
            rebuilt += r.stderr.matches(REBUILT).count();
        }
        assert_eq!(rebuilt, 1);
        sound(&fx.root);
    }
}

#[test]
fn a_damaged_cached_revision_is_built_again() {
    let fx = Fixture::new("app");
    fx.commit_all();
    let want = skim(&fx.root, &["review"]);
    let cached = std::fs::read_dir(fx.root.join(".skim"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("base-")
        })
        .expect("review caches the base");
    for table in ["findings", "symbols"] {
        damage_table(&cached, table);
        let r = skim(&fx.root, &["review"]);
        same(table, &r, &want);
        assert!(!r.stderr.contains(REBUILT), "{}", r.stderr);
    }
    cut_rows(&cached);
    same("cut", &skim(&fx.root, &["review"]), &want);
}

#[test]
fn a_second_index_waits_for_the_first_and_says_so() {
    let fx = Fixture::new("app");
    skim(&fx.root, &["index"]);
    std::fs::write(fx.root.join("src/late.ts"), "export const late = 1;\n").unwrap();
    let held = rusqlite::Connection::open(index_of(&fx.root)).unwrap();
    held.execute_batch("BEGIN IMMEDIATE").unwrap();
    let root = fx.root.clone();
    let second = std::thread::spawn(move || skim(&root, &["index"]));
    // longer than the 5 s after which it used to give up
    std::thread::sleep(Duration::from_secs(7));
    held.execute_batch("ROLLBACK").unwrap();
    let r = second.join().unwrap();
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        r.stderr.matches("waiting for another skim").count(),
        1,
        "{}",
        r.stderr
    );
}
