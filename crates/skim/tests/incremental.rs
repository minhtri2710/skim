//! The incremental index equals a fresh index after every kind of edit, and an edit that leaves a file's interface alone
//! does not re-extract the files that import it.

use std::path::Path;

use skim::index::frontend::Native;
use skim::index::{IndexReport, index_workspace};
use skim::ops::Session;
use skim::store::{Store, open_database};
use skim::testgen::{Failure, Gen, INVALID, Outcome, run_generated, seeds};
use skim::tmpdir::TmpDir;
use skim::workspace::load_workspace;

const FILES: &[(&str, &str)] = &[
    (
        "tsconfig.json",
        "{\"compilerOptions\":{\"strict\":true,\"module\":\"esnext\",\"moduleResolution\":\"bundler\",\"target\":\"es2022\"},\"include\":[\"src\"]}\n",
    ),
    (
        "src/core.ts",
        "export const LIMIT = 10;\nexport function price(n: number): number {\n  return n * 2;\n}\nexport class Repo {\n  find(id: string) {\n    return { id };\n  }\n}\n",
    ),
    (
        "src/mid.ts",
        "import { price, LIMIT } from './core';\nexport function total(n: number) {\n  return price(n) + LIMIT;\n}\n",
    ),
    (
        "src/top.ts",
        "import { total } from './mid';\nexport function show(n: number) {\n  return total(n);\n}\n",
    ),
    (
        "src/side.ts",
        "import { Repo } from './core';\nexport function load(id: string) {\n  return new Repo().find(id);\n}\n",
    ),
];

fn project(label: &str) -> TmpDir {
    let root = TmpDir::canonical(label);
    for (path, text) in FILES {
        write(&root, path, text);
    }
    root
}

fn write(root: &Path, path: &str, text: &str) {
    let p = root.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn index(root: &Path, store: &Store) -> IndexReport {
    let ws = load_workspace(&root.to_string_lossy()).unwrap();
    index_workspace(&ws, store, &Native).unwrap()
}

fn fresh_dump(root: &Path) -> String {
    let store = open_database(":memory:").unwrap();
    index(root, &store);
    store.dump().unwrap().to_json()
}

/// Indexes the project, applies the edit, indexes again and returns the second report; the store then equals a fresh one.
fn after(label: &str, edit: impl Fn(&Path)) -> IndexReport {
    let root = project(label);
    let store = open_database(":memory:").unwrap();
    let first = index(&root, &store);
    assert_eq!(first.reextracted.len(), 4);
    edit(&root);
    let report = index(&root, &store);
    assert_eq!(
        store.dump().unwrap().to_json(),
        fresh_dump(&root),
        "{label}: the incremental store differs from a fresh index"
    );
    report
}

fn replace(root: &Path, path: &str, from: &str, to: &str) {
    let text = std::fs::read_to_string(root.join(path)).unwrap();
    assert!(text.contains(from), "{from}");
    write(root, path, &text.replace(from, to));
}

#[test]
fn a_body_edit_re_extracts_only_the_edited_file() {
    let r = after("inc-body", |root| {
        replace(
            root,
            "src/core.ts",
            "return n * 2;",
            "const doubled = n * 2;\n  return doubled;",
        );
    });
    assert_eq!(r.reextracted, ["src/core.ts"]);
}

#[test]
fn a_signature_edit_re_extracts_the_files_that_reach_it() {
    let r = after("inc-signature", |root| {
        replace(
            root,
            "src/core.ts",
            "price(n: number): number",
            "price(n: number, tax: number): number",
        );
    });
    assert_eq!(
        r.reextracted,
        ["src/core.ts", "src/mid.ts", "src/side.ts", "src/top.ts"]
    );
}

#[test]
fn an_inferred_return_type_edit_is_a_signature_edit() {
    let r = after("inc-inferred", |root| {
        replace(
            root,
            "src/core.ts",
            "return { id };",
            "return { id, name: id };",
        );
    });
    assert!(
        r.reextracted.contains(&"src/side.ts".to_string()),
        "{:?}",
        r.reextracted
    );
}

#[test]
fn a_constant_edit_is_an_interface_edit() {
    let r = after("inc-constant", |root| {
        replace(root, "src/core.ts", "LIMIT = 10", "LIMIT = 20");
    });
    assert!(
        r.reextracted.contains(&"src/mid.ts".to_string()),
        "{:?}",
        r.reextracted
    );
}

#[test]
fn an_effect_edit_in_a_body_stays_in_its_file() {
    let r = after("inc-effect", |root| {
        replace(
            root,
            "src/core.ts",
            "return n * 2;",
            "fetch('http://example.test/price');\n  return n * 2;",
        );
    });
    assert_eq!(r.reextracted, ["src/core.ts"]);
}

#[test]
fn an_import_edit_re_extracts_the_importer() {
    let r = after("inc-import", |root| {
        replace(
            root,
            "src/top.ts",
            "import { total } from './mid';",
            "import { price as total } from './core';",
        );
    });
    assert!(r.reextracted.contains(&"src/top.ts".to_string()));
}

#[test]
fn a_rename_and_a_delete_match_a_fresh_index() {
    after("inc-rename", |root| {
        std::fs::rename(root.join("src/mid.ts"), root.join("src/middle.ts")).unwrap();
        replace(root, "src/top.ts", "'./mid'", "'./middle'");
    });
    after("inc-delete", |root| {
        std::fs::remove_file(root.join("src/side.ts")).unwrap();
    });
}

/// Indexes the settled project, applies the edit, settles the tree again and checks the index equals a fresh one: the
/// stat cache must not trust a file whose size and mtime are unchanged but whose content is not.
fn after_settled(label: &str, edit: impl Fn(&Path)) {
    let root = project(label);
    settle(&root);
    let store = open_database(":memory:").unwrap();
    index(&root, &store);
    edit(&root);
    settle(&root);
    index(&root, &store);
    assert_eq!(
        store.dump().unwrap().to_json(),
        fresh_dump(&root),
        "{label}: the incremental store differs from a fresh index"
    );
}

#[test]
fn a_rewrite_or_swap_that_keeps_size_and_mtime_is_read_again() {
    after_settled("inc-restored-mtime", |root| {
        replace(root, "src/core.ts", "n * 2", "n * 3");
    });
    let root = project("inc-swap");
    write(&root, "src/a.ts", "export const a = 1;\n");
    write(&root, "src/b.ts", "export const b = 2;\n");
    settle(&root);
    let store = open_database(":memory:").unwrap();
    index(&root, &store);
    std::fs::rename(root.join("src/a.ts"), root.join("src/t.ts")).unwrap();
    std::fs::rename(root.join("src/b.ts"), root.join("src/a.ts")).unwrap();
    std::fs::rename(root.join("src/t.ts"), root.join("src/b.ts")).unwrap();
    index(&root, &store);
    assert_eq!(store.dump().unwrap().to_json(), fresh_dump(&root));
}

#[test]
fn an_edit_of_an_extended_config_inside_or_outside_the_project_matches_a_fresh_index() {
    // the extended config sits in the project, or above it where no index reads it as a source
    // (paths resolve from the config that declares them)
    for (label, base_path, extends, src) in [
        (
            "inc-extends",
            "app/tsconfig.base.json",
            "./tsconfig.base.json",
            "./src",
        ),
        (
            "inc-extends-outer",
            "tsconfig.base.json",
            "../tsconfig.base.json",
            "./app/src",
        ),
    ] {
        let base = |dir: &str| {
            format!(
                "{{\"compilerOptions\":{{\"strict\":true,\"paths\":{{\"@x/*\":[\"{src}/{dir}/*\"]}}}}}}\n"
            )
        };
        let outer = TmpDir::canonical(label);
        let root = outer.join("app");
        write(&outer, base_path, &base("x"));
        write(
            &root,
            "tsconfig.json",
            &format!("{{\"extends\":\"{extends}\",\"include\":[\"src\"]}}\n"),
        );
        write(
            &root,
            "src/x/a.ts",
            "export function a(n: number) { return n; }\n",
        );
        write(
            &root,
            "src/y/a.ts",
            "export function a(s: string) { return s; }\n",
        );
        write(
            &root,
            "src/m.ts",
            "import { a } from '@x/a';\nexport function m() { return a(1 as any); }\n",
        );
        let store = open_database(":memory:").unwrap();
        index(&root, &store);
        write(&outer, base_path, &base("y"));
        index(&root, &store);
        assert_eq!(
            store.dump().unwrap().to_json(),
            fresh_dump(&root),
            "{label}: the incremental store differs from a fresh index"
        );
    }
}

#[test]
fn an_unchanged_tree_re_extracts_nothing() {
    let r = after("inc-none", |_| {});
    assert!(r.reextracted.is_empty());
}

const API: &str = "openapi: 3.0.3\ninfo: { title: pay, version: \"1\" }\npaths:\n  /payments:\n    post:\n      responses:\n        \"201\": { description: created }\n";

/// Dates every file of the tree long before now: a file read within RACY_MS of its mtime is read again on the next
/// run and its stat cache rewritten, which a settled workspace does not need.
fn settle(root: &Path) {
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    let mut dirs = vec![root.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else {
                std::fs::File::options()
                    .write(true)
                    .open(p)
                    .unwrap()
                    .set_modified(t)
                    .unwrap();
            }
        }
    }
}

/// A file edited just now is read again by every run, but that alone is no reason to write: each write makes the plans of
/// the commands beside it stale. Once the file is old enough, one write makes it trusted.
#[test]
fn a_file_read_again_is_noted_once_it_can_be_trusted() {
    let root = project("inc-young");
    let db = root.join("skim.db").to_string_lossy().into_owned();
    let store = open_database(&db).unwrap();
    let other = open_database(&db).unwrap();
    let core = root.join("src/core.ts");
    // young however long the test takes
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    settle(&root);
    set_time(&core, later);
    index(&root, &store);
    let writes = |what: &str, wanted: bool| {
        let before = other.data_version().unwrap();
        let report = index(&root, &store);
        assert!(report.reextracted.is_empty(), "{what}");
        assert_eq!(other.data_version().unwrap() != before, wanted, "{what}");
    };
    let stat_of = |store: &Store| {
        let stats = store.list_file_stats().unwrap();
        stats.into_iter().find(|s| s.path == "src/core.ts").unwrap()
    };
    writes("a young file", false);

    // an edit that shows in nothing but the text
    let read_at = stat_of(&store).checked_ms;
    replace(&root, "src/core.ts", "n * 2", "n * 3");
    set_time(&core, later);
    let scratch = open_database(":memory:").unwrap();
    index(&root, &scratch);
    let mut stat = stat_of(&store);
    let now = stat_of(&scratch);
    (stat.ctime_ms, stat.ino) = (now.ctime_ms, now.ino);
    assert_eq!((stat.size, stat.mtime_ms), (now.size, now.mtime_ms));
    assert_eq!(stat.checked_ms, read_at);
    store.upsert_file_stat(&stat).unwrap();
    assert_eq!(index(&root, &store).reextracted, ["src/core.ts"]);
    assert_eq!(store.dump().unwrap().to_json(), fresh_dump(&root));

    // read right after its last edit, which is long ago by now
    settle(&root);
    index(&root, &store);
    let mut stat = stat_of(&store);
    stat.checked_ms = stat.mtime_ms;
    store.upsert_file_stat(&stat).unwrap();
    writes("a file now old enough", true);
    assert!(stat_of(&store).checked_ms > stat.checked_ms);
    writes("a trusted file", false);
}

type Edit = fn(&Path);

fn linked(label: &str) -> TmpDir {
    let root = project(label);
    write(
        &root,
        "skim.workspace.yaml",
        "projects:\n  - { name: app, path: . }\n",
    );
    write(&root, "openapi.yaml", API);
    settle(&root);
    root
}

/// Links are rebuilt from files that are not extracted (API documents, the workspace file), so editing, adding or
/// removing one changes the stored links without re-extracting anything, and the store still equals a fresh index.
#[test]
fn a_link_only_edit_relinks_without_re_extracting() {
    let edits: [(&str, Edit); 3] = [
        ("edit", |r| {
            write(r, "openapi.yaml", &API.replace("/payments", "/pay"))
        }),
        ("remove", |r| {
            std::fs::remove_file(r.join("openapi.yaml")).unwrap()
        }),
        ("add", |r| {
            write(r, "openapi-v2.yaml", &API.replace("/payments", "/v2"))
        }),
    ];
    for (name, edit) in edits {
        let root = linked(&format!("inc-link-{name}"));
        let store = open_database(":memory:").unwrap();
        let first = index(&root, &store);
        assert!(first.relinked, "{name}: the first index writes links");
        let routes = store.dump().unwrap().to_json();
        edit(&root);
        settle(&root);
        let r = index(&root, &store);
        assert!(r.reextracted.is_empty(), "{name}: {:?}", r.reextracted);
        assert!(r.relinked, "{name}: the stored links changed");
        assert_ne!(store.dump().unwrap().to_json(), routes, "{name}");
        assert_eq!(
            store.dump().unwrap().to_json(),
            fresh_dump(&root),
            "{name}: differs from a fresh index"
        );
        assert!(
            !index(&root, &store).relinked,
            "{name}: a second run is clean"
        );
    }
}

/// A clean workspace is read in a snapshot: a connection holding the write lock of the index file neither blocks nor
/// is blocked by it, from opening the database to the report.
#[test]
fn a_clean_index_takes_no_write_lock() {
    let root = linked("inc-clean-readonly");
    let db = root.join("skim.db").to_string_lossy().into_owned();
    {
        let store = open_database(&db).unwrap();
        index(&root, &store);
    }
    let writer = rusqlite::Connection::open(&db).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = std::time::Instant::now();
    let store = open_database(&db).unwrap();
    let report = index(&root, &store);
    assert!(
        started.elapsed() < std::time::Duration::from_millis(2000),
        "waited on the writer"
    );
    assert!(report.reextracted.is_empty() && report.removed.is_empty() && !report.relinked);
    assert_eq!(report.scanned, 4);
    writer.execute_batch("ROLLBACK").unwrap();
}

/// Two sessions on one index file: whatever B writes, A's next refresh reports a new generation, though A's own
/// plan finds the index clean, and A's facts equal a fresh index.
#[test]
fn a_refresh_after_another_sessions_write_advances_the_generation() {
    let root = linked("inc-two-sessions");
    let db = root.join("skim.db").to_string_lossy().into_owned();
    let root_s = root.to_string_lossy().into_owned();
    let mut a = Session::new(&root_s, open_database(&db).unwrap()).unwrap();
    let mut b = Session::new(&root_s, open_database(&db).unwrap()).unwrap();
    a.refresh().unwrap();
    let primed = a.generation();
    assert!(!a.refresh().unwrap().relinked);
    assert_eq!(
        a.generation(),
        primed,
        "a clean refresh keeps the generation"
    );
    let edits: [(&str, Edit); 3] = [
        ("source", |r| replace(r, "src/core.ts", "n * 2", "n * 30")),
        ("link", |r| {
            write(r, "openapi.yaml", &API.replace("/payments", "/pay"))
        }),
        ("removal", |r| {
            std::fs::remove_file(r.join("src/side.ts")).unwrap()
        }),
    ];
    for (name, edit) in edits {
        edit(&root);
        settle(&root);
        let written = b.refresh().unwrap();
        assert!(
            !written.reextracted.is_empty() || !written.removed.is_empty() || written.relinked,
            "{name}: B wrote nothing"
        );
        let before = a.generation();
        let seen = a.refresh().unwrap();
        assert!(
            seen.reextracted.is_empty() && seen.removed.is_empty() && !seen.relinked,
            "{name}: A's plan is clean"
        );
        assert!(
            a.generation() > before,
            "{name}: A reuses the generation of facts B replaced"
        );
        assert_eq!(
            a.store.dump().unwrap().to_json(),
            fresh_dump(&root),
            "{name}"
        );
        assert_eq!(a.refresh().unwrap().generation, seen.generation);
    }
}

/// A declaration file no config lists is an input of the files that import it: added, edited or removed, the index
/// equals a fresh one.
#[test]
fn a_declaration_no_config_lists_is_an_input() {
    const USE: &str = "import { late } from '../types/late';\nexport function total(n: number) {\n  return late(n);\n}\n";
    for config in [false, true] {
        let root = TmpDir::canonical(&format!("inc-declaration-{config}"));
        if config {
            write(&root, FILES[0].0, FILES[0].1);
        }
        write(&root, "src/use.ts", USE);
        let store = open_database(":memory:").unwrap();
        // the first index has the file, so that each step is one the stored facts do not already fit
        for returns in [Some("number"), None, Some("string"), Some("number")] {
            match returns {
                Some(t) => write(
                    &root,
                    "types/late.d.ts",
                    &format!("export declare function late(n: number): {t};\n"),
                ),
                None => std::fs::remove_file(root.join("types/late.d.ts")).unwrap(),
            }
            index(&root, &store);
            assert_eq!(
                store.dump().unwrap().to_json(),
                fresh_dump(&root),
                "config {config}: late returns {returns:?}"
            );
        }
    }
}

/// A file an import leads to is an input of the importing file though it is no project file: JSON, a source outside
/// "include", one git ignores, also behind another, a linked package, one above the root, one of another project of
/// the workspace, a reference path. Added,
/// edited or removed, the index equals a fresh one, and a run after it finds nothing to do.
#[test]
fn a_file_an_import_leads_to_is_an_input() {
    const NUMBER: &str = "export function late(n: number): number { return n; }\n";
    const STRING: &str = "export function late(n: number): string { return String(n); }\n";
    const GLOBAL: [&str; 2] = [
        "declare function late(n: number): number;\n",
        "declare function late(n: number): string;\n",
    ];
    let import = |from: &str| {
        format!(
            "import {{ late }} from '{from}';\nexport function total(n: number) {{\n  return late(n);\n}}\n"
        )
    };
    let paths = FILES[0].1.replace(
        "\"strict\":true",
        "\"strict\":true,\"paths\":{\"@gen/*\":[\"./gen/*\"]}",
    );
    let json = "import data from './data.json';\nexport function total() {\n  return data;\n}\n";
    let reference = "/// <reference path=\"../glob/g.ts\" />\nexport function total() {\n  return late(1);\n}\n";
    let cases = [
        (
            "json",
            json.to_string(),
            "src/data.json",
            ["{\"a\":1}\n", "{\"a\":\"x\"}\n"],
        ),
        (
            "outside",
            import("../lib/late"),
            "lib/late.ts",
            [NUMBER, STRING],
        ),
        (
            "ignored",
            import("../gen/late"),
            "gen/late.ts",
            [NUMBER, STRING],
        ),
        (
            "paths",
            import("@gen/late"),
            "gen/late.ts",
            [NUMBER, STRING],
        ),
        (
            "behind",
            import("../gen/index"),
            "gen/late.ts",
            [NUMBER, STRING],
        ),
        (
            "linked",
            import("@a/core"),
            "packages/core/late.ts",
            [NUMBER, STRING],
        ),
        (
            "above",
            import("../../above/late"),
            "../above/late.ts",
            [NUMBER, STRING],
        ),
        ("reference", reference.to_string(), "glob/g.ts", GLOBAL),
    ];
    for (name, text, file, versions) in cases {
        let dir = TmpDir::canonical(&format!("inc-leads-{name}"));
        let root = dir.join("w");
        write(&root, "src/use.ts", &text);
        write(
            &root,
            "tsconfig.json",
            if name == "paths" { &paths } else { FILES[0].1 },
        );
        write(&root, ".gitignore", "gen/\nnode_modules\n");
        git_init(&root);
        if name == "behind" {
            write(&root, "gen/index.ts", "export * from './late';\n");
        }
        if name == "linked" {
            write(
                &root,
                "packages/core/package.json",
                "{\"name\":\"@a/core\",\"types\":\"late.ts\"}\n",
            );
            std::fs::create_dir_all(root.join("node_modules/@a")).unwrap();
            std::os::unix::fs::symlink("../../packages/core", root.join("node_modules/@a/core"))
                .unwrap();
        }
        let store = open_database(":memory:").unwrap();
        index(&root, &store);
        for text in [Some(versions[0]), Some(versions[1]), None] {
            match text {
                Some(t) => write(&root, file, t),
                None => std::fs::remove_file(root.join(file)).unwrap(),
            }
            let report = index(&root, &store);
            assert_eq!(report.reextracted, ["src/use.ts"], "{name}: {text:?}");
            assert_eq!(
                store.dump().unwrap().to_json(),
                fresh_dump(&root),
                "{name}: {text:?}"
            );
            assert!(
                index(&root, &store).reextracted.is_empty(),
                "{name}: {text:?}"
            );
        }
    }
}

/// A package name that resolves to nothing is resolved again on every run: neither the listing nor the lockfile tells
/// when a linked package is built, the project's own name gets its file, or an install comes after the first index.
#[test]
fn a_package_that_was_not_there_is_resolved_again() {
    use std::os::unix::fs::symlink;
    const LATE: &str = "export declare function late(n: number): number;\n";
    type Step = fn(&Path);
    // what brings the package, and what takes it away; None where only the lockfile tells that it is gone
    let cases: [(&str, &str, Step, Option<Step>); 5] = [
        (
            "linked outside",
            "lib",
            |r| write(r, "../outer/lib/a.d.ts", LATE),
            Some(|r| std::fs::remove_file(r.join("../outer/lib/a.d.ts")).unwrap()),
        ),
        (
            "linked inside, ignored",
            "inner",
            |r| write(r, "gen/inner/a.d.ts", LATE),
            Some(|r| std::fs::remove_file(r.join("gen/inner/a.d.ts")).unwrap()),
        ),
        (
            "the link",
            "again",
            |r| symlink("../../outer/again", r.join("node_modules/again")).unwrap(),
            Some(|r| std::fs::remove_file(r.join("node_modules/again")).unwrap()),
        ),
        (
            "own name",
            "me/late",
            |r| write(r, "gen/late.ts", LATE),
            Some(|r| std::fs::remove_file(r.join("gen/late.ts")).unwrap()),
        ),
        (
            "install",
            "dep",
            |r| write(r, "node_modules/dep/index.d.ts", LATE),
            None,
        ),
    ];
    for (name, import, come, go) in cases {
        let dir = TmpDir::canonical("inc-comes-back");
        let root = dir.join("w");
        write(&root, "tsconfig.json", FILES[0].1);
        write(&root, ".gitignore", "gen/\nnode_modules\n");
        write(&root, "package-lock.json", "{\"lockfileVersion\":3}\n");
        write(
            &root,
            "package.json",
            "{\"name\":\"me\",\"exports\":{\"./late\":\"./gen/late.ts\"}}\n",
        );
        git_init(&root);
        let types = "{\"types\":\"a.d.ts\"}\n";
        write(&root, "../outer/lib/package.json", types);
        write(&root, "gen/inner/package.json", types);
        write(&root, "../outer/again/package.json", types);
        write(&root, "../outer/again/a.d.ts", LATE);
        std::fs::create_dir_all(root.join("node_modules")).unwrap();
        symlink("../../outer/lib", root.join("node_modules/lib")).unwrap();
        symlink("../gen/inner", root.join("node_modules/inner")).unwrap();
        write(
            &root,
            "src/use.ts",
            &format!(
                "import {{ late }} from '{import}';\nexport function total(n: number) {{\n  return late(n);\n}}\n"
            ),
        );
        let store = open_database(":memory:").unwrap();
        index(&root, &store);
        let mut steps = vec![come];
        steps.extend(go.into_iter().flat_map(|go| [go, come]));
        for (i, step) in steps.iter().enumerate() {
            step(&root);
            assert_eq!(
                index(&root, &store).reextracted,
                ["src/use.ts"],
                "{name} {i}"
            );
            assert_eq!(
                store.dump().unwrap().to_json(),
                fresh_dump(&root),
                "{name}: step {i}"
            );
        }
    }
}

/// A linked package that names another file as its types is read there, though both files were there all along.
#[test]
fn a_linked_package_can_change_its_types_file() {
    let dir = TmpDir::canonical("inc-types-field");
    let root = dir.join("w");
    write(&root, "tsconfig.json", FILES[0].1);
    write(
        &root,
        "src/use.ts",
        "import { late } from 'lib';\nexport function total(n: number) {\n  return late(n);\n}\n",
    );
    for (file, returns) in [("a", "number"), ("b", "string")] {
        let text = format!("export declare function late(n: number): {returns};\n");
        write(&root, &format!("../lib/{file}.d.ts"), &text);
    }
    write(&root, "../lib/package.json", "{\"types\":\"a.d.ts\"}\n");
    std::fs::create_dir_all(root.join("node_modules")).unwrap();
    std::os::unix::fs::symlink("../../lib", root.join("node_modules/lib")).unwrap();
    let store = open_database(":memory:").unwrap();
    index(&root, &store);
    write(&root, "../lib/package.json", "{\"types\":\"b.d.ts\"}\n");
    assert_eq!(index(&root, &store).reextracted, ["src/use.ts"]);
    assert_eq!(store.dump().unwrap().to_json(), fresh_dump(&root));
}

/// A run with nothing changed writes nothing, though the imports that resolve to nothing are resolved again.
#[test]
fn unresolved_imports_do_not_make_a_run_write() {
    let root = TmpDir::canonical("inc-unresolved-clean");
    write(&root, "tsconfig.json", FILES[0].1);
    write(
        &root,
        "src/use.ts",
        "import fs from 'node:fs';\nimport path from 'path';\nimport React from 'react';\nimport './a.css';\nexport const all = [fs, path, React];\n",
    );
    settle(&root);
    let store = open_database(":memory:").unwrap();
    index(&root, &store);
    let changes = store.db.total_changes();
    assert!(index(&root, &store).reextracted.is_empty());
    assert_eq!(store.db.total_changes(), changes);
}

/// The same for a file of another project of the workspace, by a relative path and through "paths", renames included.
#[test]
fn a_file_of_another_project_is_an_input() {
    let mapped = FILES[0].1.replace(
        "\"strict\":true",
        "\"strict\":true,\"paths\":{\"@two/*\":[\"../two/*\"]}",
    );
    for file in ["two/types/late.d.ts", "two/src/late.ts"] {
        for (config, base) in [(FILES[0].1, "../../two/"), (mapped.as_str(), "@two/")] {
            let root = TmpDir::canonical("inc-other-project");
            let name = file.trim_end_matches(".ts").trim_end_matches(".d");
            let from = name.replacen("two/", base, 1);
            write(
                &root,
                "skim.workspace.yaml",
                "projects: [{name: one, path: one}, {name: two, path: two}]\n",
            );
            write(&root, "one/tsconfig.json", config);
            write(&root, "two/tsconfig.json", FILES[0].1);
            write(&root, "two/src/own.ts", "export const own = 1;\n");
            write(
                &root,
                "one/src/use.ts",
                &format!(
                    "import {{ late }} from '{from}';\nexport function total(n: number) {{\n  return late(n);\n}}\n"
                ),
            );
            let returning = |t: &str| format!("export declare function late(n: number): {t};\n");
            write(&root, file, &returning("number"));
            let store = open_database(":memory:").unwrap();
            index(&root, &store);
            let renamed = file.replace("late", "later");
            let rename = |a: &str, b: &str| std::fs::rename(root.join(a), root.join(b)).unwrap();
            let steps: [(&str, &dyn Fn()); 6] = [
                ("rename", &|| rename(file, &renamed)),
                ("rename back", &|| rename(&renamed, file)),
                ("remove", &|| std::fs::remove_file(root.join(file)).unwrap()),
                ("add", &|| write(&root, file, &returning("string"))),
                ("edit", &|| write(&root, file, &returning("number"))),
                ("nothing", &|| {}),
            ];
            for (what, step) in steps {
                step();
                let report = index(&root, &store);
                assert_eq!(
                    report.reextracted.contains(&"one/src/use.ts".to_string()),
                    what != "nothing",
                    "{from}: {what}"
                );
                assert_eq!(
                    store.dump().unwrap().to_json(),
                    fresh_dump(&root),
                    "{from}: {what}"
                );
            }
        }
    }
}

/// A project that itself lies in a node_modules directory has the dependencies it has elsewhere, and a package in its
/// own node_modules is still none.
#[test]
fn a_project_inside_node_modules_keeps_its_dependencies() {
    let dir = TmpDir::canonical("inc-in-modules");
    let root = dir.join("node_modules/pkg");
    write(&root, "tsconfig.json", FILES[0].1);
    write(
        &root,
        "src/use.ts",
        "import { late } from './late';\nimport data from './data.json';\nimport { dep } from 'dep';\nexport function total(n: number) {\n  return late(n);\n}\nexport function all() {\n  return [data, dep];\n}\n",
    );
    let package = "node_modules/dep/index.d.ts";
    write(&root, package, "export declare const dep: number;\n");
    let late = |t: &str| format!("export declare function late(n: number): {t};\n");
    write(&root, "src/late.ts", &late("number"));
    write(&root, "src/data.json", "{\"a\":1}\n");
    let store = open_database(":memory:").unwrap();
    index(&root, &store);
    let edits = [
        ("src/late.ts", Some(late("string"))),
        ("src/data.json", Some("{\"a\":\"x\"}\n".to_string())),
        ("src/data.json", None),
        ("src/late.ts", None),
    ];
    for (file, text) in edits {
        match &text {
            Some(t) => write(&root, file, t),
            None => std::fs::remove_file(root.join(file)).unwrap(),
        }
        let report = index(&root, &store);
        assert!(
            report.reextracted.contains(&"src/use.ts".to_string()),
            "{file}: {text:?}"
        );
        assert_eq!(
            store.dump().unwrap().to_json(),
            fresh_dump(&root),
            "{file}: {text:?}"
        );
    }
    write(&root, package, "export declare const dep: string;\n");
    assert!(index(&root, &store).reextracted.is_empty());
}

/// An import that resolves to nothing is no dependency on the project file its text is the path of.
#[test]
fn an_unresolved_import_is_not_the_file_it_reads_like() {
    let root = TmpDir::canonical("inc-reads-like");
    let paths =
        "{\"compilerOptions\":{\"paths\":{\"src/*\":[\"./none/*\"]}},\"include\":[\"src\"]}\n";
    write(&root, "tsconfig.json", paths);
    write(
        &root,
        "src/a.ts",
        "import { b } from 'src/b.ts';\nexport const a = b;\n",
    );
    write(&root, "src/b.ts", "export const b = 1;\n");
    let store = open_database(":memory:").unwrap();
    index(&root, &store);
    write(&root, "src/b.ts", "export const b = 'x';\n");
    assert_eq!(index(&root, &store).reextracted, ["src/b.ts"]);
    write(&root, "none/b.ts", "export const b = 2;\n");
    assert_eq!(index(&root, &store).reextracted, ["src/a.ts"]);
    assert_eq!(store.dump().unwrap().to_json(), fresh_dump(&root));
}

fn git_init(root: &Path) {
    let done = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    assert!(done.success());
}

/// Runs another index of the same file inside the plan of the first: the plan is stale when it comes to write.
struct Racing<'a> {
    inner: Native,
    other: &'a Path,
    db: &'a str,
    raced: std::cell::Cell<bool>,
    plans: std::cell::Cell<u32>,
    fail_extract: bool,
}

struct RacingProject<'a> {
    inner: Box<dyn skim::index::ProjectFrontend + 'a>,
    fail: bool,
}

impl skim::index::ProjectFrontend for RacingProject<'_> {
    fn is_project_file(&self, f: &str) -> bool {
        self.inner.is_project_file(f)
    }
    fn ambient_files(&self) -> Vec<String> {
        self.inner.ambient_files()
    }
    fn outer_files(&self) -> Vec<String> {
        self.inner.outer_files()
    }
    fn loose_files(&self) -> Vec<String> {
        self.inner.loose_files()
    }
    fn reads(&self) -> Option<&skim::reads::Reads> {
        self.inner.reads()
    }
    fn imported_files(
        &mut self,
        f: &str,
        l: &str,
        t: &mut Option<String>,
    ) -> Result<Vec<String>, String> {
        self.inner.imported_files(f, l, t)
    }
    fn extract(
        &mut self,
        changed: &[String],
        langs: &std::collections::HashMap<String, skim::lang::Lang>,
        emit: &mut dyn FnMut(&str, skim::index::FileFacts) -> Result<(), String>,
    ) -> Result<(), String> {
        self.inner.extract(changed, langs, emit)?;
        if self.fail {
            Err("disk full".into())
        } else {
            Ok(())
        }
    }
}

impl skim::index::Frontends for Racing<'_> {
    fn project<'a>(
        &'a self,
        ws: &'a skim::workspace::Workspace,
        wp: &'a skim::workspace::WorkspaceProject,
        files: &[String],
    ) -> Result<Box<dyn skim::index::ProjectFrontend + 'a>, String> {
        self.plans.set(self.plans.get() + 1);
        if !self.raced.replace(true) {
            replace(self.other, "src/core.ts", "n * 2", "n * 30");
            let other = open_database(self.db).unwrap();
            index(self.other, &other);
        }
        Ok(Box::new(RacingProject {
            inner: self.inner.project(ws, wp, files)?,
            fail: self.fail_extract,
        }))
    }
    fn resolve_lsp(
        &self,
        ws: &skim::workspace::Workspace,
        store: &Store,
        wp: &skim::workspace::WorkspaceProject,
        cx: &skim::index::LspContext,
        sites: &[skim::lsp::LspSite],
    ) -> Result<skim::index::LspOutcome, String> {
        self.inner.resolve_lsp(ws, store, wp, cx, sites)
    }
}

/// An edit committed by another connection after the plan read the index: the plan is made again, nothing it
/// computed is written, and the result equals a fresh index.
#[test]
fn a_plan_overtaken_by_another_writer_is_made_again() {
    let root = project("inc-overtaken");
    let db = root.join("skim.db").to_string_lossy().into_owned();
    let store = open_database(&db).unwrap();
    index(&root, &store);
    write(&root, "src/side.ts", "export const side = 1;\n");
    settle(&root);
    let fe = Racing {
        inner: Native,
        other: &root,
        db: &db,
        raced: false.into(),
        plans: 0.into(),
        fail_extract: false,
    };
    let ws = load_workspace(&root.to_string_lossy()).unwrap();
    let report = skim::index::index_workspace(&ws, &store, &fe).unwrap();
    assert_eq!(fe.plans.get(), 2, "the overtaken plan was not made again");
    assert!(
        report.reextracted.is_empty(),
        "the new plan finds the other writer's work done: {:?}",
        report.reextracted
    );
    assert_eq!(store.dump().unwrap().to_json(), fresh_dump(&root));
}

/// A failure while writing rolls back everything the run wrote, links and their digest included.
#[test]
fn a_failed_write_keeps_the_previous_index_and_links() {
    let root = linked("inc-rollback");
    let db = root.join("skim.db").to_string_lossy().into_owned();
    let store = open_database(&db).unwrap();
    index(&root, &store);
    let before = store.dump().unwrap().to_json();
    let key = store.meta("links").unwrap();
    replace(&root, "src/core.ts", "n * 2", "n * 30");
    write(&root, "openapi.yaml", &API.replace("/payments", "/pay"));
    let fe = Racing {
        inner: Native,
        other: &root,
        db: &db,
        raced: true.into(),
        plans: 0.into(),
        fail_extract: true,
    };
    let ws = load_workspace(&root.to_string_lossy()).unwrap();
    assert_eq!(
        skim::index::index_workspace(&ws, &store, &fe).unwrap_err(),
        "disk full"
    );
    assert_eq!(store.dump().unwrap().to_json(), before);
    assert_eq!(store.meta("links").unwrap(), key);
    index(&root, &store);
    assert_eq!(store.dump().unwrap().to_json(), fresh_dump(&root));
}

/// The ranked search's derived tables (search words with docs, call-graph priors), which the dump leaves out.
fn search_state(store: &Store) -> String {
    let mut st = store
        .db
        .prepare(
            "SELECT s.id, t.name, t.scope, t.signature, t.doc, r.prior FROM symbols s JOIN symbol_text t ON t.rowid = s.rowid
             LEFT JOIN symbol_rank r ON r.id = s.id ORDER BY s.id",
        )
        .unwrap();
    let rows: Vec<String> = st
        .query_map([], |r| {
            Ok(format!(
                "{}|{}|{}|{}|{}|{:?}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<f64>>(5)?
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let texts: i64 = store
        .db
        .query_row("SELECT count(*) FROM symbol_text", [], |r| r.get(0))
        .unwrap();
    format!("{texts}\n{}", rows.join("\n"))
}

/// What a ranked search answers, BM25 statistics included: after any edit it is what a fresh index answers.
fn answers(store: &Store) -> Vec<(Vec<String>, i64)> {
    ["price total", "repo find", "doubles a price", "load", "n"]
        .iter()
        .map(|q| {
            let (s, t) = store.ranked_symbols(q, "", 50).unwrap();
            (s.into_iter().map(|s| s.id).collect(), t)
        })
        .collect()
}

/// Doc-only, call-only, rename and delete edits leave the search tables and answers equal to a fresh index's.
#[test]
fn search_tables_follow_every_edit_like_a_fresh_index() {
    let edits: [(&str, Edit); 4] = [
        ("doc", |r| {
            replace(
                r,
                "src/core.ts",
                "export function price",
                "/** Doubles a price. */\nexport function price",
            )
        }),
        ("call", |r| {
            replace(
                r,
                "src/side.ts",
                "new Repo().find(id)",
                "new Repo().find(id) && total(1)",
            );
            replace(
                r,
                "src/side.ts",
                "from './core';",
                "from './core';\nimport { total } from './mid';",
            );
        }),
        ("rename", |r| {
            std::fs::rename(r.join("src/mid.ts"), r.join("src/middle.ts")).unwrap();
            replace(r, "src/top.ts", "'./mid'", "'./middle'");
        }),
        ("delete", |r| {
            std::fs::remove_file(r.join("src/side.ts")).unwrap()
        }),
    ];
    let root = project("inc-search");
    let store = open_database(":memory:").unwrap();
    index(&root, &store);
    for (name, edit) in edits {
        edit(&root);
        index(&root, &store);
        let fresh = open_database(":memory:").unwrap();
        index(&root, &fresh);
        assert_eq!(search_state(&store), search_state(&fresh), "{name}");
        assert_eq!(answers(&store), answers(&fresh), "{name}");
    }
    assert!(
        search_state(&store).contains("doubles"),
        "the doc comment is indexed"
    );
}

/// A clean read writes nothing, the search tables included; a failed write leaves them as they were.
#[test]
fn search_tables_are_written_only_with_the_facts() {
    let root = linked("inc-search-clean");
    let db = root.join("skim.db").to_string_lossy().into_owned();
    let store = open_database(&db).unwrap();
    index(&root, &store);
    let before = search_state(&store);
    let changes = store.db.total_changes();
    assert!(index(&root, &store).reextracted.is_empty());
    assert_eq!(
        store.db.total_changes(),
        changes,
        "a clean index writes nothing"
    );
    replace(&root, "src/core.ts", "n * 2", "n * 30");
    let fe = Racing {
        inner: Native,
        other: &root,
        db: &db,
        raced: true.into(),
        plans: 0.into(),
        fail_extract: true,
    };
    let ws = load_workspace(&root.to_string_lossy()).unwrap();
    assert!(index_workspace(&ws, &store, &fe).is_err());
    assert_eq!(search_state(&store), before);
}

/// Saves a new text of one file while the extraction of a plan runs, after its facts are built and before they are
/// written: the time an editor's save can land between reading a file and writing what was read from it.
struct Saving<'a> {
    root: &'a Path,
    file: &'a str,
    texts: std::cell::RefCell<Vec<String>>,
    plans: std::cell::Cell<u32>,
}

struct SavingProject<'a> {
    inner: Box<dyn skim::index::ProjectFrontend + 'a>,
    saving: &'a Saving<'a>,
}

impl skim::index::ProjectFrontend for SavingProject<'_> {
    fn is_project_file(&self, f: &str) -> bool {
        self.inner.is_project_file(f)
    }
    fn ambient_files(&self) -> Vec<String> {
        self.inner.ambient_files()
    }
    fn outer_files(&self) -> Vec<String> {
        self.inner.outer_files()
    }
    fn loose_files(&self) -> Vec<String> {
        self.inner.loose_files()
    }
    fn reads(&self) -> Option<&skim::reads::Reads> {
        self.inner.reads()
    }
    fn imported_files(
        &mut self,
        f: &str,
        l: &str,
        t: &mut Option<String>,
    ) -> Result<Vec<String>, String> {
        self.inner.imported_files(f, l, t)
    }
    fn extract(
        &mut self,
        changed: &[String],
        langs: &std::collections::HashMap<String, skim::lang::Lang>,
        emit: &mut dyn FnMut(&str, skim::index::FileFacts) -> Result<(), String>,
    ) -> Result<(), String> {
        let s = self.saving;
        self.inner.extract(changed, langs, &mut |file, ff| {
            if file == s.file
                && let Some(text) = s.texts.borrow_mut().pop()
            {
                write(s.root, s.file, &text);
            }
            emit(file, ff)
        })
    }
}

impl skim::index::Frontends for Saving<'_> {
    fn project<'a>(
        &'a self,
        ws: &'a skim::workspace::Workspace,
        wp: &'a skim::workspace::WorkspaceProject,
        files: &[String],
    ) -> Result<Box<dyn skim::index::ProjectFrontend + 'a>, String> {
        self.plans.set(self.plans.get() + 1);
        Ok(Box::new(SavingProject {
            inner: Native.project(ws, wp, files)?,
            saving: self,
        }))
    }
    fn resolve_lsp(
        &self,
        ws: &skim::workspace::Workspace,
        store: &Store,
        wp: &skim::workspace::WorkspaceProject,
        cx: &skim::index::LspContext,
        sites: &[skim::lsp::LspSite],
    ) -> Result<skim::index::LspOutcome, String> {
        Native.resolve_lsp(ws, store, wp, cx, sites)
    }
}

fn ids(store: &Store, query: &str) -> Vec<String> {
    store
        .ranked_symbols(query, "", 50)
        .unwrap()
        .0
        .into_iter()
        .map(|s| s.id)
        .collect()
}

/// A save between extracting a file and writing its facts never commits facts, docs and content hash of different
/// versions of the file: the plan is made again against the saved text, written as a fresh index writes it, for the
/// facts written at once and for the ones held back for a language server alike.
#[test]
fn a_save_during_extraction_is_indexed_like_a_fresh_index() {
    const OLD: &str = "def pay(n):\n    \"\"\"Charges the card.\"\"\"\n    return n\n";
    const NEW: &str = "def pay(n):\n    \"\"\"Refunds the order.\"\"\"\n    return n\n";
    for lsp in [false, true] {
        let root = TmpDir::canonical(&format!("inc-save-{lsp}"));
        write(&root, "pay.py", OLD);
        if lsp {
            write(
                &root,
                ".skim-rules.yaml",
                "lsp:\n  enabled: true\n  servers:\n    python: { command: [\"skim-no-such-language-server\"] }\n",
            );
        }
        let store = open_database(":memory:").unwrap();
        let fe = Saving {
            root: &root,
            file: "pay.py",
            texts: vec![NEW.to_string()].into(),
            plans: 0.into(),
        };
        let ws = load_workspace(&root.to_string_lossy()).unwrap();
        index_workspace(&ws, &store, &fe).unwrap();
        assert_eq!(fe.plans.get(), 2, "lsp {lsp}: the plan was not made again");
        let fresh = open_database(":memory:").unwrap();
        index(&root, &fresh);
        assert_eq!(
            store.dump().unwrap().to_json(),
            fresh.dump().unwrap().to_json(),
            "lsp {lsp}"
        );
        assert_eq!(search_state(&store), search_state(&fresh), "lsp {lsp}");
        assert_eq!(ids(&store, "refunds order"), ["pay.py#pay"], "lsp {lsp}");
        assert!(ids(&store, "charges card").is_empty(), "lsp {lsp}");
        // an incremental run after it is as clean as after any index
        assert!(index(&root, &store).reextracted.is_empty(), "lsp {lsp}");
    }
}

/// A file saved during every plan's extraction fails the run and keeps the previous index; the next run indexes the
/// file as it is then.
#[test]
fn a_file_saved_under_every_plan_keeps_the_previous_index() {
    let root = project("inc-saves");
    let store = open_database(":memory:").unwrap();
    index(&root, &store);
    let before = store.dump().unwrap().to_json();
    let searched = search_state(&store);
    replace(&root, "src/core.ts", "n * 2", "n * 30");
    let texts: Vec<String> = (0..20)
        .map(|i| format!("/** Version {i}. */\nexport function price(n: number): number {{\n  return n * {i};\n}}\n"))
        .collect();
    let fe = Saving {
        root: &root,
        file: "src/core.ts",
        texts: texts.into(),
        plans: 0.into(),
    };
    let ws = load_workspace(&root.to_string_lossy()).unwrap();
    let err = index_workspace(&ws, &store, &fe).unwrap_err();
    assert!(err.contains("changed under 8 plans"), "{err}");
    assert!(err.ends_with("run this again"), "{err}");
    assert_eq!(store.dump().unwrap().to_json(), before);
    assert_eq!(search_state(&store), searched);
    index(&root, &store);
    assert_eq!(store.dump().unwrap().to_json(), fresh_dump(&root));
}

/// Does something to the workspace at one stage of a run: "listed" once the files are listed, "loaded" once the configs
/// are read, "extract" once the keys are made, "emit" when the first facts are built, "extracted" when all are.
struct Acting<'a> {
    stage: &'a str,
    act: &'a dyn Fn(u32),
    /// Whether every plan does it, not only the first.
    always: bool,
    plans: std::cell::Cell<u32>,
}

impl Acting<'_> {
    fn at(&self, stage: &str) {
        let plan = self.plans.get();
        if stage == self.stage && (self.always || plan == 1) {
            (self.act)(plan);
        }
    }
}

struct ActingProject<'a> {
    inner: Box<dyn skim::index::ProjectFrontend + 'a>,
    acting: &'a Acting<'a>,
}

impl skim::index::ProjectFrontend for ActingProject<'_> {
    fn is_project_file(&self, f: &str) -> bool {
        self.inner.is_project_file(f)
    }
    fn ambient_files(&self) -> Vec<String> {
        self.inner.ambient_files()
    }
    fn outer_files(&self) -> Vec<String> {
        self.inner.outer_files()
    }
    fn loose_files(&self) -> Vec<String> {
        self.inner.loose_files()
    }
    fn reads(&self) -> Option<&skim::reads::Reads> {
        self.inner.reads()
    }
    fn imported_files(
        &mut self,
        f: &str,
        l: &str,
        t: &mut Option<String>,
    ) -> Result<Vec<String>, String> {
        self.inner.imported_files(f, l, t)
    }
    fn extract(
        &mut self,
        changed: &[String],
        langs: &std::collections::HashMap<String, skim::lang::Lang>,
        emit: &mut dyn FnMut(&str, skim::index::FileFacts) -> Result<(), String>,
    ) -> Result<(), String> {
        self.acting.at("extract");
        let first = std::cell::Cell::new(true);
        self.inner.extract(changed, langs, &mut |file, facts| {
            if first.replace(false) {
                self.acting.at("emit");
            }
            emit(file, facts)
        })?;
        self.acting.at("extracted");
        Ok(())
    }
}

impl skim::index::Frontends for Acting<'_> {
    fn project<'a>(
        &'a self,
        ws: &'a skim::workspace::Workspace,
        wp: &'a skim::workspace::WorkspaceProject,
        files: &[String],
    ) -> Result<Box<dyn skim::index::ProjectFrontend + 'a>, String> {
        self.plans.set(self.plans.get() + 1);
        self.at("listed");
        let inner = Native.project(ws, wp, files)?;
        self.at("loaded");
        Ok(Box::new(ActingProject {
            inner,
            acting: self,
        }))
    }
    fn resolve_lsp(
        &self,
        ws: &skim::workspace::Workspace,
        store: &Store,
        wp: &skim::workspace::WorkspaceProject,
        cx: &skim::index::LspContext,
        sites: &[skim::lsp::LspSite],
    ) -> Result<skim::index::LspOutcome, String> {
        Native.resolve_lsp(ws, store, wp, cx, sites)
    }
}

/// Two actions in one run.
struct Both<'a>(&'a Acting<'a>, &'a Acting<'a>);

impl skim::index::Frontends for Both<'_> {
    fn project<'a>(
        &'a self,
        ws: &'a skim::workspace::Workspace,
        wp: &'a skim::workspace::WorkspaceProject,
        files: &[String],
    ) -> Result<Box<dyn skim::index::ProjectFrontend + 'a>, String> {
        self.1.plans.set(self.1.plans.get() + 1);
        self.1.at("listed");
        let inner = self.0.project(ws, wp, files)?;
        self.1.at("loaded");
        Ok(Box::new(ActingProject {
            inner,
            acting: self.1,
        }))
    }
    fn resolve_lsp(
        &self,
        ws: &skim::workspace::Workspace,
        store: &Store,
        wp: &skim::workspace::WorkspaceProject,
        cx: &skim::index::LspContext,
        sites: &[skim::lsp::LspSite],
    ) -> Result<skim::index::LspOutcome, String> {
        Native.resolve_lsp(ws, store, wp, cx, sites)
    }
}

/// A file made, edited or removed at any stage of a run, and put back or not before it ends, leaves an index that is
/// right or that the next run puts right.
#[test]
fn a_change_during_a_run_leaves_no_lasting_error() {
    const TSC: &str = "{\"compilerOptions\":{\"strict\":false},\"include\":[\"src\"]}\n";
    let texts: &[(&str, &str)] = &[
        FILES[0],
        FILES[1],
        (
            "src/use.ts",
            "import { price } from './core';\nimport { late } from './late';\nimport { amb } from '../types/amb';\nexport function total(n: number) {\n  return [price(n), late(n), amb(n)];\n}\n",
        ),
        (
            "types/amb.d.ts",
            "export declare function amb(n: number): number;\n",
        ),
        ("pay.py", "def pay(n):\n    return n\n"),
        (
            "use.py",
            "from pay import pay\ndef go(n):\n    return pay(n)\n",
        ),
    ];
    let changes = [
        (
            "src/late.ts",
            Some("export function late(n: number): string { return ''; }\n"),
        ),
        (
            "src/core.ts",
            Some("export function price(n: number): string { return ''; }\n"),
        ),
        ("src/core.ts", None),
        (
            "types/amb.d.ts",
            Some("export declare function amb(n: number): string;\n"),
        ),
        ("tsconfig.json", Some(TSC)),
        ("tsconfig.json", None),
        ("pay.py", Some("class pay:\n    pass\n")),
        ("pay.py", None),
    ];
    let set = |root: &Path, file: &str, text: Option<&str>| match text {
        Some(t) => write(root, file, t),
        None => {
            let _ = std::fs::remove_file(root.join(file));
        }
    };
    for (file, text) in changes {
        let before = texts.iter().find(|(f, _)| *f == file).map(|(_, t)| *t);
        for stage in ["listed", "loaded", "extract", "emit", "extracted"] {
            for back in [false, true] {
                let root = TmpDir::canonical("inc-during");
                for (f, t) in texts {
                    write(&root, f, t);
                }
                let store = open_database(":memory:").unwrap();
                let act = |_| set(&root, file, text);
                let fe = Acting {
                    stage,
                    act: &act,
                    always: false,
                    plans: 0.into(),
                };
                let ws = load_workspace(&root.to_string_lossy()).unwrap();
                let told = format!("{file} {text:?} at {stage}, back {back}");
                index_workspace(&ws, &store, &fe).unwrap_or_else(|e| panic!("{told}: {e}"));
                if back {
                    set(&root, file, before);
                }
                index(&root, &store);
                assert_eq!(store.dump().unwrap().to_json(), fresh_dump(&root), "{told}");
            }
        }
    }
}

/// A file that is changed and put back while a run reads it leaves nothing of the text in between.
#[test]
fn a_text_that_was_there_only_during_a_run_leaves_no_facts() {
    for (file, during) in [
        (
            "src/core.ts",
            "export function price(n: number): string { return ''; }\nexport const LIMIT = '';\nexport class Repo {}\n",
        ),
        ("pay.py", "class pay:\n    pass\n"),
    ] {
        let root = project("inc-between");
        write(&root, "pay.py", "def pay(n):\n    return n\n");
        write(
            &root,
            "use.py",
            "from pay import pay\ndef go(n):\n    return pay(n)\n",
        );
        let text = std::fs::read_to_string(root.join(file)).unwrap();
        let store = open_database(":memory:").unwrap();
        index(&root, &store);
        // only the importers are extracted, so no fact is made from the file itself
        replace(&root, "src/mid.ts", "+ LIMIT", "- LIMIT");
        replace(&root, "use.py", "pay(n)", "pay(n + 1)");
        let act = |_| write(&root, file, during);
        let fe = Acting {
            stage: "extract",
            act: &act,
            always: false,
            plans: 0.into(),
        };
        let back = |_| write(&root, file, &text);
        let undo = Acting {
            stage: "extracted",
            act: &back,
            always: false,
            plans: 0.into(),
        };
        let both = Both(&fe, &undo);
        let ws = load_workspace(&root.to_string_lossy()).unwrap();
        index_workspace(&ws, &store, &both).unwrap();
        assert_eq!(store.dump().unwrap().to_json(), fresh_dump(&root), "{file}");
    }
}

/// What the compiler finds during a run and the keys were not made from leaves no lasting facts, though the files are
/// as before when the run ends: a file that takes the place of the one an import names, a directory that is away, and a
/// global declaration that is away while the configs are read.
#[test]
fn what_only_the_compiler_saw_leaves_no_lasting_facts() {
    type Step = fn(&Path);
    let cases: [(&str, [&str; 2], [Step; 2]); 3] = [
        (
            "before",
            ["extract", "extracted"],
            [
                |r| {
                    write(
                        r,
                        "types/amb.ts",
                        "export function amb(n: number): string { return ''; }\n",
                    )
                },
                |r| std::fs::remove_file(r.join("types/amb.ts")).unwrap(),
            ],
        ),
        (
            "directory",
            ["extract", "extracted"],
            [
                |r| std::fs::rename(r.join("types"), r.join("away")).unwrap(),
                |r| std::fs::rename(r.join("away"), r.join("types")).unwrap(),
            ],
        ),
        (
            "global",
            ["listed", "loaded"],
            [
                |r| std::fs::rename(r.join("src/g.d.ts"), r.join("g.away")).unwrap(),
                |r| std::fs::rename(r.join("g.away"), r.join("src/g.d.ts")).unwrap(),
            ],
        ),
    ];
    for (name, stages, steps) in cases {
        let root = project(&format!("inc-saw-{name}"));
        write(
            &root,
            "types/amb.d.ts",
            "export declare function amb(n: number): number;\n",
        );
        write(&root, "src/g.d.ts", "declare const g: number;\n");
        write(
            &root,
            "src/use.ts",
            "import { price } from './core';\nimport { amb } from '../types/amb';\nexport function total(n: number) {\n  return [price(n), amb(n), g];\n}\n",
        );
        let store = open_database(":memory:").unwrap();
        index(&root, &store);
        // use.ts is extracted again, but its imports are not resolved again
        replace(&root, "src/core.ts", "return n * 2", "return String(n)");
        replace(
            &root,
            "src/core.ts",
            "(n: number): number",
            "(n: number): string",
        );
        let (first, second) = (|_| steps[0](&root), |_| steps[1](&root));
        let acting = |stage, act| Acting {
            stage,
            act,
            always: false,
            plans: 0.into(),
        };
        let (a, b) = (acting(stages[0], &first), acting(stages[1], &second));
        let ws = load_workspace(&root.to_string_lossy()).unwrap();
        index_workspace(&ws, &store, &Both(&a, &b)).unwrap();
        index(&root, &store);
        assert_eq!(store.dump().unwrap().to_json(), fresh_dump(&root), "{name}");
    }
}

/// An API document that is changed while a run waits for the write lock, and put back after it, leaves no links of the
/// text in between.
#[test]
fn a_document_changed_before_the_write_leaves_no_links() {
    let root = linked("inc-doc");
    let db = root.join("skim.db").to_string_lossy().into_owned();
    let store = open_database(&db).unwrap();
    index(&root, &store);
    replace(&root, "src/core.ts", "n * 2", "n * 30");
    // no other young file makes the next run write
    settle(&root);
    let writer = std::cell::RefCell::new(None);
    let act = |_| {
        let other = open_database(&db).unwrap();
        other.db.execute_batch("BEGIN IMMEDIATE").unwrap();
        let root = root.to_path_buf();
        *writer.borrow_mut() = Some(std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(700));
            write(&root, "openapi.yaml", &API.replace("/payments", "/pay"));
            other.db.execute_batch("ROLLBACK").unwrap();
        }));
    };
    let fe = Acting {
        stage: "extracted",
        act: &act,
        always: false,
        plans: 0.into(),
    };
    let ws = load_workspace(&root.to_string_lossy()).unwrap();
    index_workspace(&ws, &store, &fe).unwrap();
    writer.take().unwrap().join().unwrap();
    write(&root, "openapi.yaml", API);
    index(&root, &store);
    assert_eq!(store.dump().unwrap().to_json(), fresh_dump(&root));
}

/// A file a key names that has another text under every plan is never written, and the earlier index stays.
#[test]
fn an_input_changed_under_every_plan_keeps_the_previous_index() {
    let root = project("inc-restless");
    let store = open_database(":memory:").unwrap();
    index(&root, &store);
    let before = store.dump().unwrap().to_json();
    replace(&root, "src/top.ts", "total(n)", "total(n + 1)");
    let act = |plan| {
        let text = format!(
            "export const LIMIT = {plan};\nexport const price = (n: number) => n;\nexport class Repo {{ find(id: string) {{ return id; }} }}\n"
        );
        write(&root, "src/core.ts", &text);
    };
    let fe = Acting {
        stage: "extract",
        act: &act,
        always: true,
        plans: 0.into(),
    };
    let ws = load_workspace(&root.to_string_lossy()).unwrap();
    let err = index_workspace(&ws, &store, &fe).unwrap_err();
    assert!(err.contains("changed under 8 plans"), "{err}");
    assert_eq!(store.dump().unwrap().to_json(), before);
    index(&root, &store);
    assert_eq!(store.dump().unwrap().to_json(), fresh_dump(&root));
}

/// Files the compiler reads though no listing or no key names them do not make a plan fail: it is made at most twice,
/// and once when they are old.
#[test]
fn files_no_key_names_do_not_hold_up_a_run() {
    let root = TmpDir::canonical("inc-unnamed");
    write(
        &root,
        "tsconfig.json",
        "{\"compilerOptions\":{\"module\":\"esnext\",\"moduleResolution\":\"bundler\",\"typeRoots\":[\"./roots\"]},\"include\":[\"src\"]}\n",
    );
    write(&root, ".gitignore", "gen/\nroots/\nnode_modules\n");
    write(&root, ".skim-rules.yaml", "exclude: ['^out/']\n");
    git_init(&root);
    write(
        &root,
        "src/use.ts",
        "import { a } from '../gen/a';\nimport { b } from '../out/b';\nimport { c } from '@a/core';\nimport { d } from 'dep';\nimport { e } from './Case';\nimport { f } from './nowhere';\nexport const all = [a, b, c, d, e, f, typeof root];\n",
    );
    for (file, text) in [
        ("gen/a.ts", "export const a = 1;\n"),
        ("out/b.ts", "export const b = 1;\n"),
        (
            "packages/core/package.json",
            "{\"name\":\"@a/core\",\"types\":\"c.ts\"}\n",
        ),
        ("packages/core/c.ts", "export const c = 1;\n"),
        (
            "node_modules/dep/index.d.ts",
            "export declare const d: number;\n",
        ),
        ("src/case.ts", "export const e = 1;\n"),
        ("roots/r/index.d.ts", "declare const root: number;\n"),
    ] {
        write(&root, file, text);
    }
    std::fs::create_dir_all(root.join("node_modules/@a")).unwrap();
    let link = std::os::unix::fs::symlink::<&str, std::path::PathBuf>;
    link("../../packages/core", root.join("node_modules/@a/core")).unwrap();
    link("nothing.ts", root.join("src/dangling.ts")).unwrap();
    let run = || {
        let store = open_database(":memory:").unwrap();
        let fe = Acting {
            stage: "",
            act: &|_| {},
            always: false,
            plans: 0.into(),
        };
        let ws = load_workspace(&root.to_string_lossy()).unwrap();
        index_workspace(&ws, &store, &fe).unwrap();
        assert!(index(&root, &store).reextracted.is_empty());
        fe.plans.get()
    };
    assert!(run() <= 2);
    std::thread::sleep(std::time::Duration::from_millis(2100));
    assert_eq!(run(), 1);
}

/// A Python docstring is the string literal after the header: a comment after its closing quotes and the body after
/// it are not searchable as the function's documentation.
#[test]
fn only_the_docstring_of_a_python_function_is_its_doc() {
    let root = TmpDir::canonical("inc-docstring");
    write(
        &root,
        "svc.py",
        "def settle(n):\n    \"\"\"Settles the ledger.\"\"\"  # see ticket\n    total = n\n    return \"quixotically\" + str(total)\n",
    );
    let store = open_database(":memory:").unwrap();
    index(&root, &store);
    assert_eq!(ids(&store, "settles ledger"), ["svc.py#settle"]);
    assert!(ids(&store, "quixotically").is_empty());
    assert!(ids(&store, "ticket").is_empty());
}

// ---- generated action sequences: the incremental index against a fresh one ----

/// A module of the generated workspace: a TypeScript file src/m<d>.ts defining f<id>, or a Python file py/p<d>.py
/// defining g<id>, optionally importing another module's function.
#[derive(Clone, Debug)]
struct Module {
    id: u32,
    /// The stem of the imported module and the id of its function when written.
    import: Option<(String, u32)>,
    k: u32,
    extra: bool,
    doc: bool,
    effect: bool,
}

impl Module {
    fn render(&self, path: &str) -> String {
        let doc = |what: &str| {
            if self.doc {
                what.to_string()
            } else {
                String::new()
            }
        };
        if path.ends_with(".ts") {
            let import = self.import.as_ref().map_or(String::new(), |(stem, id)| {
                format!("import {{ f{id} }} from '@m/{stem}';\n")
            });
            let call = self
                .import
                .as_ref()
                .map_or("n".to_string(), |(_, id)| format!("f{id}(n)"));
            format!(
                "{import}{}export function f{}(n: number{}): number {{\n  {}return {call} + {};\n}}\n",
                doc(&format!("/** Adds {} to a total. */\n", self.k)),
                self.id,
                if self.extra { ", tax = 0" } else { "" },
                if self.effect {
                    "fetch('http://example.test/x');\n  "
                } else {
                    ""
                },
                self.k
            )
        } else {
            let import = self.import.as_ref().map_or(String::new(), |(stem, id)| {
                format!("from {stem} import g{id}\n\n\n")
            });
            let call = self
                .import
                .as_ref()
                .map_or("n".to_string(), |(_, id)| format!("g{id}(n)"));
            format!(
                "{import}def g{}(n{}):\n    {}return {call} + {}\n",
                self.id,
                if self.extra { ", tax=0" } else { "" },
                doc(&format!("\"\"\"Adds {} to a total.\"\"\"\n    ", self.k)),
                self.k
            )
        }
    }
}

/// What the generated workspace holds; the files on disk are rendered from it.
struct Model {
    modules: std::collections::BTreeMap<String, Module>,
    alias: bool,
    rules: usize,
    next_id: u32,
    /// Seconds since the epoch of the next explicit mtime: long before now, so a file's stat is trusted when it matches.
    clock: u64,
}

/// One change to the files on disk.
#[derive(Clone, Debug)]
enum Op {
    /// Writes text; with Some(t) the mtime is set to t seconds, else it is the time of the write.
    Write(String, String, Option<u64>),
    /// Writes text and sets the mtime back to what the file had (a tool that preserves times).
    Rewrite(String, String),
    Remove(String),
    Rename(String, String),
    /// Swaps two files through renames: each path then names the other's inode, size and mtime.
    Swap(String, String),
    Mtime(String, Option<u64>),
}

#[derive(Clone, Copy, Debug)]
enum Who {
    A,
    B,
}

/// How an index run is disturbed: its extraction fails after writing facts, another connection commits an edit
/// while it plans, or a file is saved while it extracts.
#[derive(Clone, Debug)]
enum Fault {
    None,
    Fail,
    Race(Vec<Op>),
    Save(Vec<Op>),
}

#[derive(Clone, Debug)]
enum Action {
    Edit(&'static str, Vec<Op>),
    Index(Who, Fault),
}

const TS_BASE: &str = "{\"compilerOptions\":{\"strict\":true,\"module\":\"esnext\",\"moduleResolution\":\"bundler\",\"target\":\"es2022\",\"paths\":{\"@m/*\":[\"DIR/*\"]}}}\n";
const RULES: [&str; 3] = [
    "builtinPatterns: true\n",
    "effects:\n  - { language: typescript, module: '^@m/', member: '^f', kind: db-write, operation: save }\n",
    "exclude: ['^py/']\n",
];

impl Model {
    fn new() -> (Model, Vec<Op>) {
        let mut m = Model {
            modules: Default::default(),
            alias: true,
            rules: 0,
            next_id: 0,
            clock: 1_000_000_000,
        };
        let mut ops = vec![
            Op::Write(
                "tsconfig.json".into(),
                "{\"extends\":\"./tsconfig.base.json\",\"include\":[\"src\"]}\n".into(),
                Some(m.clock),
            ),
            m.base(),
            Op::Write(".skim-rules.yaml".into(), RULES[0].into(), Some(m.clock)),
        ];
        for (path, import) in [
            ("src/m0.ts", None),
            ("src/m1.ts", Some("m0")),
            ("src/m2.ts", Some("m1")),
            ("py/p0.py", None),
            ("py/p1.py", Some("p0")),
        ] {
            let import = import.map(|s: &str| (s.to_string(), m.id_of(s)));
            let module = Module {
                id: m.fresh_id(),
                import,
                k: 1,
                extra: false,
                doc: false,
                effect: false,
            };
            ops.push(Op::Write(path.into(), module.render(path), Some(m.clock)));
            m.modules.insert(path.into(), module);
        }
        (m, ops)
    }

    fn fresh_id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id
    }

    fn id_of(&self, stem: &str) -> u32 {
        self.modules
            .iter()
            .find(|(p, _)| stem_of(p) == stem)
            .map_or(99, |(_, m)| m.id)
    }

    fn tick(&mut self, g: &mut Gen) -> Option<u64> {
        self.clock += 1 + g.below(100) as u64;
        // a fifth of the writes get the time of the write: within the racy margin, read again until it is old
        (!g.chance(20)).then_some(self.clock)
    }

    fn base(&self) -> Op {
        let dir = if self.alias { "src" } else { "alt" };
        Op::Write(
            "tsconfig.base.json".into(),
            TS_BASE.replace("DIR", dir),
            Some(self.clock),
        )
    }

    fn write(&mut self, path: &str, g: &mut Gen) -> Op {
        let text = self.modules[path].render(path);
        Op::Write(path.into(), text, self.tick(g))
    }

    /// A random change to the model and the operations that bring the files on disk to it.
    fn change(&mut self, g: &mut Gen) -> (&'static str, Vec<Op>) {
        let paths: Vec<String> = self.modules.keys().cloned().collect();
        let path = g.pick(&paths).clone();
        let ts = path.ends_with(".ts");
        let same_lang: Vec<String> = paths
            .iter()
            .filter(|p| p.ends_with(".ts") == ts && **p != path)
            .cloned()
            .collect();
        match g.below(14) {
            0 | 1 => {
                self.modules.get_mut(&path).unwrap().k = 1 + g.below(9) as u32;
                ("body", vec![self.write(&path, g)])
            }
            2 => {
                let m = self.modules.get_mut(&path).unwrap();
                m.extra = !m.extra;
                ("signature", vec![self.write(&path, g)])
            }
            3 => {
                let m = self.modules.get_mut(&path).unwrap();
                m.doc = !m.doc;
                ("doc", vec![self.write(&path, g)])
            }
            4 => {
                let m = self.modules.get_mut(&path).unwrap();
                m.effect = !m.effect;
                ("effect", vec![self.write(&path, g)])
            }
            5 => {
                let import = if same_lang.is_empty() || g.chance(25) {
                    None
                } else {
                    let to = g.pick(&same_lang).clone();
                    Some((stem_of(&to).to_string(), self.modules[&to].id))
                };
                self.modules.get_mut(&path).unwrap().import = import;
                ("import", vec![self.write(&path, g)])
            }
            6 => {
                let Some(new) = self.free_path(ts, g) else {
                    return ("none", vec![]);
                };
                let import = (!same_lang.is_empty() || !ts).then(|| {
                    let to = if g.chance(50) {
                        path.clone()
                    } else {
                        g.pick(&paths).clone()
                    };
                    (stem_of(&to).to_string(), self.modules[&to].id)
                });
                let module = Module {
                    id: self.fresh_id(),
                    import: import.filter(|_| g.chance(70)),
                    k: 1 + g.below(9) as u32,
                    extra: g.chance(30),
                    doc: g.chance(30),
                    effect: g.chance(30),
                };
                self.modules.insert(new.clone(), module);
                ("add", vec![self.write(&new, g)])
            }
            7 if paths.len() > 2 => {
                self.modules.remove(&path);
                ("delete", vec![Op::Remove(path)])
            }
            8 => {
                let Some(new) = self.free_path(ts, g) else {
                    return ("none", vec![]);
                };
                let m = self.modules.remove(&path).unwrap();
                self.modules.insert(new.clone(), m);
                ("rename", vec![Op::Rename(path, new)])
            }
            9 if !same_lang.is_empty() => {
                let other = g.pick(&same_lang).clone();
                let a = self.modules.remove(&path).unwrap();
                let b = self.modules.insert(other.clone(), a).unwrap();
                self.modules.insert(path.clone(), b);
                ("swap", vec![Op::Swap(path, other)])
            }
            10 => {
                // a same-length rewrite that keeps the mtime: only the inode change time tells it apart
                let m = self.modules.get_mut(&path).unwrap();
                m.k = 1 + (m.k + g.below(8) as u32) % 9;
                let text = m.render(&path);
                ("rewrite-keep-mtime", vec![Op::Rewrite(path, text)])
            }
            11 => {
                self.alias = !self.alias;
                self.clock += 1;
                ("tsconfig-extends", vec![self.base()])
            }
            12 => {
                self.rules = (self.rules + 1 + g.below(2)) % RULES.len();
                let t = self.tick(g);
                (
                    "rules",
                    vec![Op::Write(
                        ".skim-rules.yaml".into(),
                        RULES[self.rules].into(),
                        t,
                    )],
                )
            }
            _ => {
                if g.chance(50) {
                    self.clock += 1_000;
                    let t = self.clock;
                    let mut all: Vec<String> = paths;
                    all.extend(
                        ["tsconfig.json", "tsconfig.base.json", ".skim-rules.yaml"]
                            .map(String::from),
                    );
                    (
                        "settle",
                        all.into_iter().map(|p| Op::Mtime(p, Some(t))).collect(),
                    )
                } else {
                    ("touch", vec![Op::Mtime(path, None)])
                }
            }
        }
    }

    fn free_path(&self, ts: bool, g: &mut Gen) -> Option<String> {
        let free: Vec<String> = (0..10)
            .map(|d| {
                if ts {
                    format!("src/m{d}.ts")
                } else {
                    format!("py/p{d}.py")
                }
            })
            .filter(|p| !self.modules.contains_key(p))
            .collect();
        (!free.is_empty()).then(|| g.pick(&free).clone())
    }

    /// A content edit of one module, written with the time of the write (as an editor saves).
    fn save(&mut self, g: &mut Gen) -> Vec<Op> {
        let paths: Vec<String> = self.modules.keys().cloned().collect();
        let path = g.pick(&paths).clone();
        let m = self.modules.get_mut(&path).unwrap();
        m.k = 10 + g.below(90) as u32;
        vec![Op::Write(path.clone(), m.render(&path), None)]
    }
}

fn stem_of(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap();
    name.split('.').next().unwrap()
}

fn set_mtime(path: &Path, t: Option<u64>) {
    set_time(
        path,
        t.map_or_else(std::time::SystemTime::now, |s| {
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(s)
        }),
    );
}

fn set_time(path: &Path, t: std::time::SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(t)
        .unwrap();
}

/// Applies the operations; Err when one cannot be applied (an action list cut by shrinking can rename or remove a
/// file an earlier, dropped action made).
fn run_ops(root: &Path, ops: &[Op]) -> Result<(), String> {
    let io = |what: &str, r: std::io::Result<()>| r.map_err(|e| format!("{what}: {e}"));
    for op in ops {
        match op {
            Op::Write(p, text, t) => {
                write(root, p, text);
                if t.is_some() {
                    set_mtime(&root.join(p), *t);
                }
            }
            Op::Rewrite(p, text) => {
                let before = std::fs::metadata(root.join(p))
                    .and_then(|m| m.modified())
                    .map_err(|e| format!("rewrite {p}: {e}"))?;
                write(root, p, text);
                set_time(&root.join(p), before);
            }
            Op::Remove(p) => io(p, std::fs::remove_file(root.join(p)))?,
            Op::Rename(a, b) => {
                if root.join(b).exists() {
                    return Err(format!("rename {a} onto {b}, which exists"));
                }
                io(a, std::fs::rename(root.join(a), root.join(b)))?
            }
            Op::Swap(a, b) => {
                let tmp = root.join("swap.tmp");
                io(a, std::fs::rename(root.join(a), &tmp))?;
                io(b, std::fs::rename(root.join(b), root.join(a)))?;
                io(a, std::fs::rename(&tmp, root.join(b)))?;
            }
            Op::Mtime(p, t) => {
                if !root.join(p).exists() {
                    return Err(format!("mtime of {p}, which is gone"));
                }
                set_mtime(&root.join(p), *t)
            }
        }
    }
    Ok(())
}

/// Disturbs one index run: see Fault.
struct Faulty<'h> {
    fail: bool,
    race: std::cell::RefCell<Option<Box<dyn FnOnce() + 'h>>>,
    save: std::cell::RefCell<Option<Box<dyn FnOnce() + 'h>>>,
}

struct FaultyProject<'a, 'h> {
    inner: Box<dyn skim::index::ProjectFrontend + 'a>,
    owner: &'a Faulty<'h>,
}

impl skim::index::ProjectFrontend for FaultyProject<'_, '_> {
    fn is_project_file(&self, f: &str) -> bool {
        self.inner.is_project_file(f)
    }
    fn ambient_files(&self) -> Vec<String> {
        self.inner.ambient_files()
    }
    fn outer_files(&self) -> Vec<String> {
        self.inner.outer_files()
    }
    fn loose_files(&self) -> Vec<String> {
        self.inner.loose_files()
    }
    fn reads(&self) -> Option<&skim::reads::Reads> {
        self.inner.reads()
    }
    fn imported_files(
        &mut self,
        f: &str,
        l: &str,
        t: &mut Option<String>,
    ) -> Result<Vec<String>, String> {
        self.inner.imported_files(f, l, t)
    }
    fn extract(
        &mut self,
        changed: &[String],
        langs: &std::collections::HashMap<String, skim::lang::Lang>,
        emit: &mut dyn FnMut(&str, skim::index::FileFacts) -> Result<(), String>,
    ) -> Result<(), String> {
        let owner = self.owner;
        self.inner.extract(changed, langs, &mut |file, ff| {
            if let Some(save) = owner.save.borrow_mut().take() {
                save();
            }
            emit(file, ff)
        })?;
        if owner.fail {
            Err("disk full".into())
        } else {
            Ok(())
        }
    }
}

impl<'h> skim::index::Frontends for Faulty<'h> {
    fn project<'a>(
        &'a self,
        ws: &'a skim::workspace::Workspace,
        wp: &'a skim::workspace::WorkspaceProject,
        files: &[String],
    ) -> Result<Box<dyn skim::index::ProjectFrontend + 'a>, String> {
        if let Some(race) = self.race.borrow_mut().take() {
            race();
        }
        Ok(Box::new(FaultyProject {
            inner: Native.project(ws, wp, files)?,
            owner: self,
        }))
    }
    fn resolve_lsp(
        &self,
        ws: &skim::workspace::Workspace,
        store: &Store,
        wp: &skim::workspace::WorkspaceProject,
        cx: &skim::index::LspContext,
        sites: &[skim::lsp::LspSite],
    ) -> Result<skim::index::LspOutcome, String> {
        Native.resolve_lsp(ws, store, wp, cx, sites)
    }
}

/// A random sequence of actions: edits, and index runs of two sessions on one index file, some disturbed.
fn actions(seed: u64, steps: usize) -> (Vec<Op>, Vec<Action>) {
    let mut g = Gen::new(seed);
    let (mut model, setup) = Model::new();
    let mut out = Vec::new();
    for _ in 0..steps {
        let action = if g.chance(55) {
            let (what, ops) = model.change(&mut g);
            Action::Edit(what, ops)
        } else {
            let who = if g.chance(70) { Who::A } else { Who::B };
            let fault = match g.below(10) {
                0 => Fault::Fail,
                1 => {
                    let (_, ops) = model.change(&mut g);
                    Fault::Race(ops)
                }
                2 => Fault::Save(model.save(&mut g)),
                _ => Fault::None,
            };
            Action::Index(who, fault)
        };
        out.push(action);
    }
    out.push(Action::Index(Who::A, Fault::None));
    (setup, out)
}

fn meta_generation(store: &Store) -> u64 {
    store
        .meta("generation")
        .unwrap()
        .and_then(|g| g.parse().ok())
        .unwrap_or(0)
}

/// Generated actions per seed: STEPS, then a last undisturbed index run.
const STEPS: usize = 24;

/// Runs the kept actions of a seed (all of them: 0..=STEPS) and checks after every undisturbed index run that the
/// index equals a fresh index of the tree (facts, search tables and ranks), that indexing again changes nothing, and
/// that the session reports the generation of the facts it read. Each check has its own failure identity.
fn run_sequence(seed: u64, keep: &[usize]) -> Outcome {
    let (setup, actions) = actions(seed, STEPS);
    // one directory per run: tests in other threads run seeds too
    static RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let root = TmpDir::canonical(&format!("inc-gen-{seed}-{n}"));
    run_ops(&root, &setup).expect("the setup writes new files");
    let root_s = root.to_string_lossy().into_owned();
    let mut a = Session::new(&root_s, skim::store::open(&root_s).unwrap()).unwrap();
    let mut b = Session::new(&root_s, skim::store::open(&root_s).unwrap()).unwrap();
    let db = root.join(".skim/skim.db").to_string_lossy().into_owned();
    let mut checks = 0;
    for &step in keep {
        let action = &actions[step];
        let fail = |identity: &'static str, detail: String| {
            Outcome::Fail(Failure {
                identity,
                step,
                detail,
            })
        };
        let (who, fault) = match action {
            Action::Edit(what, ops) => {
                if let Err(e) = run_ops(&root, ops) {
                    return fail(INVALID, format!("edit {what}: {e}"));
                }
                continue;
            }
            Action::Index(who, fault) => (who, fault),
        };
        let session = match who {
            Who::A => &mut a,
            Who::B => &mut b,
        };
        if !matches!(fault, Fault::None) {
            let before = session.store.dump().unwrap().to_json();
            let invalid = std::cell::RefCell::new(None);
            let faulty = Faulty {
                fail: matches!(fault, Fault::Fail),
                race: std::cell::RefCell::new(match fault {
                    Fault::Race(ops) => {
                        let (root, ops, root_s, invalid) =
                            (&*root, ops.clone(), root_s.clone(), &invalid);
                        Some(Box::new(move || match run_ops(root, &ops) {
                            Ok(()) => {
                                let other = skim::store::open(&root_s).unwrap();
                                index(root, &other);
                            }
                            Err(e) => *invalid.borrow_mut() = Some(e),
                        }))
                    }
                    _ => None,
                }),
                save: std::cell::RefCell::new(match fault {
                    Fault::Save(ops) => {
                        let (root, ops, invalid) = (&*root, ops.clone(), &invalid);
                        Some(Box::new(move || {
                            if let Err(e) = run_ops(root, &ops) {
                                *invalid.borrow_mut() = Some(e);
                            }
                        }))
                    }
                    _ => None,
                }),
            };
            let ws = load_workspace(&root_s).unwrap();
            let result = index_workspace(&ws, &session.store, &faulty);
            drop(faulty);
            if let Some(e) = invalid.into_inner() {
                return fail(INVALID, e);
            }
            match (result, fault) {
                (Err(e), Fault::Fail) if e == "disk full" => {
                    if session.store.dump().unwrap().to_json() != before {
                        return fail("failed-run-changed-index", String::new());
                    }
                }
                (Ok(_), _) => {}
                (r, _) => {
                    return fail(
                        "disturbed-run-ended-badly",
                        format!("{fault:?} ended with {r:?}"),
                    );
                }
            }
            // what a disturbed run leaves is checked by the next undisturbed run
            continue;
        }
        checks += 1;
        // a reader answers from its snapshot only when the index already equals the tree
        let fresh = open_database(":memory:").unwrap();
        index(&root, &fresh);
        let fresh_dump = fresh.dump().unwrap().to_json();
        let mut reader =
            Session::new(&root_s, skim::store::open_readonly(&db).unwrap().unwrap()).unwrap();
        if let Some(seen) = reader
            .read_current(|s| Ok(s.store.dump().unwrap().to_json()))
            .unwrap()
            && seen != fresh_dump
        {
            return fail(
                "stale-reader",
                format!("a reader answered from a stale index\n index {seen}\n fresh {fresh_dump}"),
            );
        }
        let report = match session.refresh() {
            Ok(r) => r,
            Err(e) => return fail("index-failed", e.to_string()),
        };
        if session.generation() != meta_generation(&session.store)
            || report.generation != session.generation()
        {
            return fail(
                "generation-mismatch",
                format!(
                    "the session reports generation {} of facts at generation {}",
                    session.generation(),
                    meta_generation(&session.store)
                ),
            );
        }
        let dump = session.store.dump().unwrap().to_json();
        if dump != fresh_dump {
            return fail(
                "differs-from-fresh",
                format!(
                    "the incremental index differs from a fresh one\n incremental {dump}\n fresh {fresh_dump}"
                ),
            );
        }
        if search_state(&session.store) != search_state(&fresh) {
            return fail("search-differs-from-fresh", String::new());
        }
        let again = session.refresh().unwrap();
        if !again.reextracted.is_empty() || !again.removed.is_empty() || again.relinked {
            return fail(
                "reindex-wrote",
                format!("indexing an unchanged tree again wrote {again:?}"),
            );
        }
    }
    Outcome::Pass { checks }
}

/// An edit that moves or removes a file an earlier, dropped action made cannot run alone: it is its own failure,
/// which shrinking never keeps in place of the one it shrinks.
#[test]
fn an_edit_that_cannot_be_made_alone_is_invalid() {
    let setup: Vec<String> = Model::new().0.modules.keys().cloned().collect();
    let (seed, i) = (1..100)
        .find_map(|seed| {
            actions(seed, STEPS).1.iter().position(|a| {
                matches!(a, Action::Edit(_, ops) if matches!(ops.first(), Some(Op::Rename(p, _) | Op::Remove(p)) if !setup.contains(p)))
            }).map(|i| (seed, i))
        })
        .unwrap();
    assert!(
        matches!(run_sequence(seed, &[i]), Outcome::Fail(f) if f.identity == INVALID),
        "seed {seed} action {i}"
    );
}

/// Generated sequences of edits (body, signature, doc, effect and import edits, adds, deletes, renames, swaps,
/// rewrites that keep the mtime, an extended tsconfig, the rules file, settled and touched times) and index runs of
/// two sessions sharing one index file, some disturbed by a failing write, a competing writer or a save during
/// extraction. SKIM_SEED=<n> replays one seed, SKIM_SEEDS=<count> explores more; a failure is shrunk to the actions
/// it needs and saved under target/skim-replays (SKIM_REPLAY=<file> runs it again).
#[test]
fn generated() {
    run_generated(
        "incremental-generated",
        "cargo test -p skim --test incremental generated",
        &replay_dir(),
        &seeds(1, 4),
        |_| STEPS + 1,
        run_sequence,
    );
}

/// Extraction runs outside the SQLite write transaction (BEGIN IMMEDIATE), so another connection can commit to the
/// same database while extraction is in progress without hitting SQLITE_BUSY; when extraction finishes, write_plan
/// sees data_version moved and re-plans against the committed state.
#[test]
fn extraction_does_not_hold_sqlite_write_lock() {
    struct ExtractWriter<'a> {
        db: &'a str,
        wrote: std::cell::Cell<bool>,
    }
    struct ExtractWriterProject<'a> {
        inner: Box<dyn skim::index::ProjectFrontend + 'a>,
        db: &'a str,
        wrote: &'a std::cell::Cell<bool>,
    }
    impl skim::index::ProjectFrontend for ExtractWriterProject<'_> {
        fn is_project_file(&self, f: &str) -> bool {
            self.inner.is_project_file(f)
        }
        fn ambient_files(&self) -> Vec<String> {
            self.inner.ambient_files()
        }
        fn outer_files(&self) -> Vec<String> {
            self.inner.outer_files()
        }
        fn loose_files(&self) -> Vec<String> {
            self.inner.loose_files()
        }
        fn reads(&self) -> Option<&skim::reads::Reads> {
            self.inner.reads()
        }
        fn imported_files(
            &mut self,
            f: &str,
            l: &str,
            t: &mut Option<String>,
        ) -> Result<Vec<String>, String> {
            self.inner.imported_files(f, l, t)
        }
        fn extract(
            &mut self,
            changed: &[String],
            langs: &std::collections::HashMap<String, skim::lang::Lang>,
            emit: &mut dyn FnMut(&str, skim::index::FileFacts) -> Result<(), String>,
        ) -> Result<(), String> {
            if !self.wrote.replace(true) {
                let other = open_database(self.db).unwrap();
                other
                    .db
                    .busy_timeout(std::time::Duration::from_millis(0))
                    .unwrap();
                other
                    .write_transaction(|| -> skim::store::Result<()> {
                        other.set_meta("concurrent_probe", "ok")
                    })
                    .expect("another writer must not be blocked by BEGIN IMMEDIATE during extract");
            }
            self.inner.extract(changed, langs, emit)
        }
    }
    impl skim::index::Frontends for ExtractWriter<'_> {
        fn project<'a>(
            &'a self,
            ws: &'a skim::workspace::Workspace,
            wp: &'a skim::workspace::WorkspaceProject,
            files: &[String],
        ) -> Result<Box<dyn skim::index::ProjectFrontend + 'a>, String> {
            Ok(Box::new(ExtractWriterProject {
                inner: Native.project(ws, wp, files)?,
                db: self.db,
                wrote: &self.wrote,
            }))
        }
        fn resolve_lsp(
            &self,
            ws: &skim::workspace::Workspace,
            store: &Store,
            wp: &skim::workspace::WorkspaceProject,
            cx: &skim::index::LspContext,
            sites: &[skim::lsp::LspSite],
        ) -> Result<skim::index::LspOutcome, String> {
            Native.resolve_lsp(ws, store, wp, cx, sites)
        }
    }

    let root = project("inc-no-lock-in-extract");
    let db = root.join("skim.db").to_string_lossy().into_owned();
    let store = open_database(&db).unwrap();
    let ws = load_workspace(&root.to_string_lossy()).unwrap();
    let fe = ExtractWriter {
        db: &db,
        wrote: std::cell::Cell::new(false),
    };
    let report = index_workspace(&ws, &store, &fe).unwrap();
    assert!(fe.wrote.get(), "probe did not run");
    assert_eq!(
        store.meta("concurrent_probe").unwrap().as_deref(),
        Some("ok")
    );
    assert_eq!(report.reextracted.len(), 4);
    assert_eq!(store.dump().unwrap().to_json(), fresh_dump(&root));
}

/// Where failures are saved: SKIM_REPLAY_DIR, else target/skim-replays of this workspace.
fn replay_dir() -> std::path::PathBuf {
    std::env::var_os("SKIM_REPLAY_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/skim-replays"),
        std::path::PathBuf::from,
    )
}

/// An env file git ignores that appears after a run listed the files is not known to that run; the next one conceals
/// its values in what was stored.
#[test]
fn an_env_file_that_appears_during_a_run_counts_from_the_next_one() {
    struct Appearing<'a>(&'a Path);
    impl skim::index::Frontends for Appearing<'_> {
        fn project<'a>(
            &'a self,
            ws: &'a skim::workspace::Workspace,
            wp: &'a skim::workspace::WorkspaceProject,
            files: &[String],
        ) -> Result<Box<dyn skim::index::ProjectFrontend + 'a>, String> {
            write(self.0, ".env", "A=Q7wzxkvjqphgt4Rm8Wd3Kz5\n");
            Native.project(ws, wp, files)
        }
        fn resolve_lsp(
            &self,
            ws: &skim::workspace::Workspace,
            store: &Store,
            wp: &skim::workspace::WorkspaceProject,
            cx: &skim::index::LspContext,
            sites: &[skim::lsp::LspSite],
        ) -> Result<skim::index::LspOutcome, String> {
            Native.resolve_lsp(ws, store, wp, cx, sites)
        }
    }
    let root = project("inc-env-appears");
    write(&root, ".gitignore", ".env\n*.db*\n");
    write(
        &root,
        "src/quote.ts",
        "export const quote = \"Q7wzxkvjqphgt4Rm8Wd3Kz5\";\n",
    );
    let ok = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&*root)
        .status()
        .unwrap();
    assert!(ok.success());
    let store = open_database(&root.join("skim.db").to_string_lossy()).unwrap();
    let ws = load_workspace(&root.to_string_lossy()).unwrap();
    index_workspace(&ws, &store, &Appearing(&root)).unwrap();
    let signature = || {
        store
            .get_symbol("src/quote.ts#quote")
            .unwrap()
            .unwrap()
            .signature
    };
    assert!(signature().contains("Q7wzx"));
    index(&root, &store);
    assert!(!signature().contains("Q7wzx"), "{}", signature());
}
