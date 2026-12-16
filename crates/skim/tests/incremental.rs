//! The incremental index equals a fresh index after every kind of edit, and an edit that leaves a file's interface alone
//! does not re-extract the files that import it.

use std::path::Path;

use skim::index::frontend::Native;
use skim::index::{IndexReport, index_workspace};
use skim::store::{Store, open_database};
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

#[test]
fn an_unchanged_tree_re_extracts_nothing() {
    let r = after("inc-none", |_| {});
    assert!(r.reextracted.is_empty());
}
