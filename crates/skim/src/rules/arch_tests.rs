//! The dependency rules end to end (test/deprules.test.ts): allowed, reachable, deprecated/undeclared/dev-in-prod/types
//! and the dependency-cruiser conditions, run on indexed fixture projects.

use std::path::Path;

use super::arch::{
    allowed_findings, cycle_findings, forbidden_findings, layer_findings, reachable_findings,
};
use super::packages::package_findings;
use crate::tmpdir::TmpDir;
use skim_core::js::Value;
use skim_core::model::FindingFact;

fn write(root: &Path, file: &str, text: &str) {
    let p = root.join(file);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_name() == ".skim" {
            continue;
        }
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_dir(&src, &dst);
        } else {
            std::fs::copy(&src, &dst).unwrap();
        }
    }
}

fn tmp(name: &str) -> TmpDir {
    TmpDir::canonical(&format!("deprules-{name}"))
}

const OFF: &str = "undeclared: null\ndevInProd: null\ntypesMissing: null\nunusedExport: null\nunusedFile: null\nunusedDependency: null\nnoCircular: null\n";

fn app_fixture(name: &str, rules: &str) -> TmpDir {
    let root = tmp(name);
    let app = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/app");
    copy_dir(&app, &root);
    let base = std::fs::read_to_string(app.join(".skim-rules.yaml")).unwrap();
    write(&root, ".skim-rules.yaml", &format!("{base}{rules}"));
    write(
        &root,
        "package.json",
        r#"{"name":"app","dependencies":{"express":"4","pg":"8","old-lib":"1","untyped-lib":"1"},"devDependencies":{"prisma-lite":"1","@types/express":"4","@types/pg":"8"}}"#,
    );
    write(
        &root,
        "node_modules/old-lib/package.json",
        r#"{"name":"old-lib","version":"1.0.0","deprecated":"use new-lib","types":"index.d.ts"}"#,
    );
    write(
        &root,
        "node_modules/old-lib/index.d.ts",
        "export declare const legacy: number;\n",
    );
    write(
        &root,
        "node_modules/untyped-lib/package.json",
        r#"{"name":"untyped-lib","version":"1.0.0","main":"index.js"}"#,
    );
    write(&root, "node_modules/untyped-lib/data.json", "{}\n");
    write(
        &root,
        "src/util/legacy.ts",
        "import { legacy } from \"old-lib\";\nimport untyped from \"untyped-lib\";\nimport data from \"untyped-lib/data.json\" with { type: \"json\" };\nexport const both = [legacy, untyped, data];\n",
    );
    write(&root, "src/util/unused.ts", "export const nothing = 0;\n");
    write(
        &root,
        "src/db.test.ts",
        "import { PrismaClient } from \"prisma-lite\";\nexport const client = new PrismaClient();\n",
    );
    write(
        &root,
        "src/seed.config.ts",
        "import { PrismaClient } from \"prisma-lite\";\nexport default new PrismaClient();\n",
    );
    root
}

/// The dependency rules' findings of the project at root.
fn run(root: &Path) -> Vec<FindingFact> {
    let ws = crate::workspace::load_workspace(root.to_str().unwrap()).unwrap();
    let store = crate::store::open_database(":memory:").unwrap();
    crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native).unwrap();
    let c = &ws.config;
    let mut all = Vec::new();
    all.extend(forbidden_findings(&store, c).unwrap());
    all.extend(layer_findings(&store, c).unwrap());
    all.extend(cycle_findings(&store, c).unwrap());
    all.extend(allowed_findings(&store, c).unwrap());
    all.extend(reachable_findings(&store, c).unwrap());
    all.extend(package_findings(&store, &ws, c).unwrap());
    all
}

fn lines(root: &Path, family: &str) -> Vec<String> {
    let mut out: Vec<String> = run(root)
        .into_iter()
        .filter(|f| f.rule_id == family || f.rule_id.starts_with(&format!("{family}:")))
        .map(|f| {
            format!(
                "{} {}:{} {}",
                f.rule_id, f.location.file, f.location.start_line, f.message
            )
        })
        .collect();
    skim_core::js::sort_strings(&mut out);
    out
}

#[test]
fn dependency_rules() {
    let defaults = app_fixture("defaults", "");
    let configured = app_fixture(
        "configured",
        r#"allowed:
  - { from: { path: "^src/(routes|consumers|server)" }, to: { path: "^src/" } }
  - { from: { path: "^src/" }, to: { package: "express|pg|prisma-lite|kafka-lite" } }
  - { from: { path: "^src/(ui|domain|util)/" }, to: { path: "^src/(util|domain)/" } }
  - { from: { path: "^src/util/legacy" }, to: { package: "old-lib|untyped-lib" } }
reachable:
  - { name: ui-not-to-format, from: { path: "^src/ui/" }, to: { path: "^src/util/format[.]ts$" }, allowed: false }
  - { name: ui-not-to-events, from: { path: "^src/ui/" }, to: { path: "^src/events[.]ts$" }, allowed: false }
deprecated: null
undeclared: null
devInProd: null
typesMissing: null
"#,
    );
    // allowed: only imports matching no allowed rule
    assert_eq!(
        lines(&configured, "allowed"),
        [
            "allowed src/ui/view.ts:1 src/ui/view.ts imports src/db.ts (local), which no allowed rule permits"
        ]
    );
    assert!(lines(&defaults, "allowed").is_empty());
    // reachable: a transitive import path is flagged with its chain; an unreachable target is not
    assert_eq!(
        lines(&configured, "reachable"),
        [
            "reachable:ui-not-to-format src/ui/view.ts:2 src/ui/view.ts reaches src/util/format.ts through 2 imports (src/ui/view.ts -> src/util/money.ts -> src/util/format.ts), which rule \"ui-not-to-format\" forbids"
        ]
    );
    // deprecated: the installed package.json deprecated notice; packages without one are quiet
    assert_eq!(
        lines(&defaults, "deprecated"),
        [
            "deprecated src/util/legacy.ts:1 src/util/legacy.ts imports the deprecated package old-lib: use new-lib"
        ]
    );
    assert!(lines(&configured, "deprecated").is_empty());
    // undeclared: imports missing from the nearest package.json
    assert_eq!(
        lines(&defaults, "undeclared"),
        [
            "undeclared src/events.ts:1 src/events.ts imports kafka-lite, which package.json does not declare"
        ]
    );
    // dev-in-prod: non-test code importing a devDependency; test files and tool config may
    assert_eq!(
        lines(&defaults, "dev-in-prod"),
        [
            "dev-in-prod src/db.ts:2 src/db.ts imports prisma-lite, declared only in devDependencies of package.json"
        ]
    );
    // types:missing: neither bundled types nor @types; @types/express counts as types; data files need none
    assert_eq!(
        lines(&defaults, "types"),
        [
            "types:missing src/util/legacy.ts:2 untyped-lib has no type declarations, so calls and effects through it may be missed; install @types/untyped-lib if it exists"
        ]
    );
}

fn arch_fixture(name: &str, rules: &str) -> TmpDir {
    let root = tmp(name);
    write(&root, ".skim-rules.yaml", &format!("{OFF}{rules}"));
    write(
        &root,
        "package.json",
        r#"{"name":"arch","dependencies":{"lodash":"4"},"devDependencies":{"vitest-lite":"1"},"peerDependencies":{"react-lite":"1"},"optionalDependencies":{"fsevents-lite":"1"}}"#,
    );
    write(
        &root,
        "src/models.ts",
        "export interface Model { x: number }\nexport const VALUE = 1;\n",
    );
    write(
        &root,
        "src/ui/typed.ts",
        "import { Model } from \"../models\";\nexport const f = (m: Model) => m.x;\n",
    );
    write(
        &root,
        "src/ui/valued.ts",
        "import { VALUE } from \"../models\";\nexport const v = VALUE;\n",
    );
    write(
        &root,
        "src/dev.ts",
        "import { tool } from \"vitest-lite\";\nexport const t = tool;\n",
    );
    write(
        &root,
        "src/dev.test.ts",
        "import { tool } from \"vitest-lite\";\nexport const t = tool;\n",
    );
    write(
        &root,
        "src/features/a/index.ts",
        "import { u } from \"./util\";\nimport { b } from \"../b/index\";\nexport const a = [u, b];\n",
    );
    write(&root, "src/features/a/util.ts", "export const u = 1;\n");
    write(&root, "src/features/b/index.ts", "export const b = 2;\n");
    write(
        &root,
        "src/entry.ts",
        "import { x } from \"./mid/x\";\nimport { d } from \"./direct\";\nexport const e = [x, d];\n",
    );
    write(
        &root,
        "src/other.ts",
        "import { d } from \"./direct\";\nexport const o = d;\n",
    );
    write(
        &root,
        "src/mid/x.ts",
        "import { db } from \"../db\";\nexport const x = db;\n",
    );
    write(
        &root,
        "src/direct.ts",
        "import { db } from \"./db\";\nexport const d = db;\n",
    );
    write(&root, "src/db.ts", "export const db = 0;\n");
    write(
        &root,
        "src/cyc/a.ts",
        "import { b } from \"./b\";\nexport const a = () => b;\n",
    );
    write(
        &root,
        "src/cyc/b.ts",
        "import { a } from \"./a\";\nexport const b = () => a;\n",
    );
    write(
        &root,
        "src/cyc/c.ts",
        "import { hub } from \"./hub\";\nexport const c = () => hub;\n",
    );
    write(
        &root,
        "src/cyc/hub.ts",
        "import { c } from \"./c\";\nexport const hub = () => c;\n",
    );
    root
}

#[test]
fn dependency_cruiser_conditions() {
    let root = arch_fixture(
        "cruiser",
        r#"forbidden:
  - name: ui-no-models
    from: { path: "^src/ui/" }
    to: { path: "^src/models[.]ts$", dependencyTypesNot: [type-only] }
  - name: no-dev
    from: { path: "^src/", pathNot: "[.]test[.]ts$" }
    to: { dependencyTypes: [npm-dev] }
  - name: no-cross-feature
    from: { path: "^src/features/([^/]+)/" }
    to: { path: "^src/features/", pathNot: "^src/features/$1/" }
  - name: no-hub-cycle
    from: { path: "^src/cyc/" }
    to: { circular: true, via: "hub" }
reachable:
  - { name: db-via-mid, from: { path: "^src/(entry|other)[.]ts$" }, to: { path: "^src/db[.]ts$", via: "^src/mid/" }, allowed: false }
"#,
    );
    // dependencyTypesNot: [type-only] exempts an import used only as a type
    assert_eq!(
        lines(&root, "forbidden:ui-no-models"),
        [
            "forbidden:ui-no-models src/ui/valued.ts:1 src/ui/valued.ts imports src/models.ts (local), which rule \"ui-no-models\" forbids"
        ]
    );
    // dependencyTypes: [npm-dev] flags production code; from.pathNot exempts the test file
    assert_eq!(
        lines(&root, "forbidden:no-dev"),
        [
            "forbidden:no-dev src/dev.ts:1 src/dev.ts imports vitest-lite (npm-dev), which rule \"no-dev\" forbids"
        ]
    );
    // $1 in to.pathNot forbids cross-feature imports and allows same-feature ones
    assert_eq!(
        lines(&root, "forbidden:no-cross-feature"),
        [
            "forbidden:no-cross-feature src/features/a/index.ts:2 src/features/a/index.ts imports src/features/b/index.ts (local), which rule \"no-cross-feature\" forbids"
        ]
    );
    // circular with via: only the import closing a cycle through a matching module
    assert_eq!(
        lines(&root, "forbidden:no-hub-cycle"),
        [
            "forbidden:no-hub-cycle src/cyc/c.ts:1 src/cyc/c.ts imports src/cyc/hub.ts (local) in the cycle src/cyc/c.ts -> src/cyc/hub.ts -> src/cyc/c.ts, which rule \"no-hub-cycle\" forbids"
        ]
    );
    // reachable with via: only paths through the via module, named in full
    assert_eq!(
        lines(&root, "reachable"),
        [
            "reachable:db-via-mid src/entry.ts:1 src/entry.ts reaches src/db.ts through 2 imports (src/entry.ts -> src/mid/x.ts -> src/db.ts), which rule \"db-via-mid\" forbids"
        ]
    );
}

#[test]
fn back_references_are_literal_text_wherever_they_stand_and_an_escaped_dollar_is_none() {
    let root = arch_fixture(
        "backrefs",
        r#"forbidden:
  - name: other-initial
    from: { path: "^src/features/([^/]+)/" }
    to: { path: "^src/features/[^$1]/" }
  - name: escaped
    from: { path: "^src/(none/)?features/my-app/" }
    to: { path: '^src/(price\$1)[.]ts$' }
"#,
    );
    write(
        &root,
        "src/features/my-app/index.ts",
        "import { p } from \"../../price$1\";\nimport { b } from \"../b/index\";\nexport const m = [p, b];\n",
    );
    write(&root, "src/price$1.ts", "export const p = 1;\n");
    let at = |rule: &str| -> Vec<String> {
        lines(&root, rule)
            .iter()
            .filter(|l| l.contains("my-app"))
            .map(|l| l.split(' ').nth(1).unwrap().to_string())
            .collect()
    };
    assert_eq!(
        at("forbidden:other-initial"),
        ["src/features/my-app/index.ts:2"]
    );
    assert_eq!(at("forbidden:escaped"), ["src/features/my-app/index.ts:1"]);
}

#[test]
fn a_back_reference_to_an_empty_group_is_the_empty_text_and_an_invalid_result_names_its_rule() {
    let to = [
        "^$1+src/db[.]ts$",
        "^$1*src/db[.]ts$",
        "^$1?src/db[.]ts$",
        "^$1{2}src/db[.]ts$",
        "^[s$1]rc/db[.]ts$",
        "^($1|x)src/db[.]ts$",
    ];
    let rules: String = to
        .iter()
        .enumerate()
        .map(|(i, to)| {
            format!("  - name: empty-{i}\n    from: {{ path: '^src/(none/)?direct' }}\n    to: {{ path: '{to}' }}\n")
        })
        .collect();
    let root = arch_fixture("empty-group", &format!("forbidden:\n{rules}"));
    for (i, to) in to.iter().enumerate() {
        assert_eq!(
            lines(&root, &format!("forbidden:empty-{i}")).len(),
            1,
            "{to}"
        );
    }

    let bad = "from: { path: '^src/(direct)' }, to: { path: '^src/[$1-9]' }";
    for (key, rule, named) in [
        (
            "forbidden",
            format!("{{ name: range, {bad} }}"),
            "forbidden rule \"range\"",
        ),
        (
            "reachable",
            format!("{{ name: range, {bad}, allowed: false }}"),
            "reachable rule \"range\"",
        ),
        ("allowed", format!("{{ {bad} }}"), "allowed.0"),
    ] {
        let root = arch_fixture(&format!("bad-{key}"), &format!("{key}:\n  - {rule}\n"));
        let (ws, store) = crate::nav::nav_tests::indexed(root.str());
        let run = match key {
            "forbidden" => forbidden_findings(&store, &ws.config),
            "reachable" => reachable_findings(&store, &ws.config),
            _ => allowed_findings(&store, &ws.config),
        };
        let error = run.unwrap_err();
        assert!(
            error.contains(named) && error.contains("[direct-9]"),
            "{error}"
        );
    }
}

#[test]
fn no_circular_names_the_shortest_cycle_through_each_member_and_the_shared_imports() {
    let root = arch_fixture("ring", "");
    let rules = std::fs::read_to_string(root.join(".skim-rules.yaml"))
        .unwrap()
        .replace("noCircular: null", "noCircular: { severity: warning }");
    write(&root, ".skim-rules.yaml", &rules);
    // a <-> b, and a -> b -> c -> a: the import a -> b is on both cycles
    write(
        &root,
        "src/ring/a.ts",
        "import { b } from \"./b\";\nexport const a = () => b;\n",
    );
    write(
        &root,
        "src/ring/b.ts",
        "import { a } from \"./a\";\nimport { c } from \"./c\";\nexport const b = () => [a, c];\n",
    );
    write(
        &root,
        "src/ring/c.ts",
        "import { a } from \"./a\";\nexport const c = () => a;\n",
    );
    let ring = run(&root)
        .into_iter()
        .find(|f| f.rule_id == "no-circular" && f.location.file.starts_with("src/ring/"))
        .unwrap();
    let e = &ring.evidence;
    let get = |v: &Value, k: &str| v.as_object().unwrap().get(k).unwrap().clone();
    assert_eq!(
        get(e, "members").to_json(),
        r#"["src/ring/a.ts","src/ring/b.ts","src/ring/c.ts"]"#
    );
    assert_eq!(
        get(e, "cycles").to_json(),
        r#"[["src/ring/a.ts","src/ring/b.ts","src/ring/a.ts"],["src/ring/a.ts","src/ring/b.ts","src/ring/c.ts","src/ring/a.ts"]]"#
    );
    let suggested: Vec<String> = get(e, "suggested")
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            format!(
                "{}>{}:{}:{}",
                get(s, "from").as_str().unwrap(),
                get(s, "to").as_str().unwrap(),
                skim_core::js::to_display(&get(s, "cycles")),
                skim_core::js::to_display(&get(s, "typeOnly"))
            )
        })
        .collect();
    assert_eq!(
        suggested,
        [
            "src/ring/a.ts>src/ring/b.ts:2:false",
            "src/ring/b.ts>src/ring/a.ts:1:false",
            "src/ring/b.ts>src/ring/c.ts:1:false"
        ]
    );
}

#[test]
fn dependency_cruiser_parity_aliased_bundled_exotic_couldnotresolve_one_field_orphan() {
    let root = tmp("parity");
    let rules = r#"exoticRequireStrings: [want]
forbidden:
  - { name: no-alias, from: { path: "^src/" }, to: { dependencyTypes: [aliased] } }
  - { name: resolvable, from: { path: "^src/" }, to: { couldNotResolve: true } }
  - { name: one-field, from: { path: "^src/" }, to: { moreThanOneDependencyType: true } }
  - { name: no-orphans, from: { orphan: true, pathNot: "[.]d[.]ts$" } }
"#;
    write(&root, ".skim-rules.yaml", &format!("{OFF}{rules}"));
    write(
        &root,
        "package.json",
        r##"{"name":"parity","dependencies":{"lodash":"4","bundled-lib":"1"},"devDependencies":{"lodash":"4"},"bundleDependencies":["bundled-lib"],"imports":{"#internal/*":"./src/internal/*.ts"}}"##,
    );
    write(
        &root,
        "tsconfig.json",
        r#"{"compilerOptions":{"module":"ESNext","moduleResolution":"Bundler","allowJs":true,"noEmit":true,"paths":{"@app/*":["./src/*"]}},"include":["src"]}"#,
    );
    write(
        &root,
        "src/a.ts",
        "import { x } from \"@app/lib/x\";\nimport { y } from \"#internal/y\";\nimport { map } from \"lodash\";\nimport b from \"bundled-lib\";\nimport { z } from \"./nope\";\nimport { w } from \"./lib/w\";\nexport const all = [x, y, map, b, z, w];\n",
    );
    write(
        &root,
        "src/c.ts",
        "declare function want(s: string): unknown;\nexport const c = want(\"./lib/w\");\n",
    );
    write(&root, "src/lib/x.ts", "export const x = 1;\n");
    write(&root, "src/lib/w.ts", "export const w = 1;\n");
    write(&root, "src/internal/y.ts", "export const y = 1;\n");
    write(&root, "src/lonely.ts", "export const alone = 1;\n");
    assert_eq!(
        lines(&root, "forbidden:no-alias"),
        [
            "forbidden:no-alias src/a.ts:1 src/a.ts imports src/lib/x.ts (local, aliased), which rule \"no-alias\" forbids",
            "forbidden:no-alias src/a.ts:2 src/a.ts imports src/internal/y.ts (local, aliased), which rule \"no-alias\" forbids",
        ]
    );
    assert_eq!(
        lines(&root, "forbidden:resolvable"),
        [
            "forbidden:resolvable src/a.ts:5 src/a.ts imports ./nope (unknown), which rule \"resolvable\" forbids"
        ]
    );
    assert_eq!(
        lines(&root, "forbidden:one-field"),
        [
            "forbidden:one-field src/a.ts:3 src/a.ts imports lodash (npm, npm-dev), which rule \"one-field\" forbids"
        ]
    );
    assert_eq!(
        lines(&root, "forbidden:no-orphans"),
        [
            "forbidden:no-orphans src/lonely.ts:1 src/lonely.ts is an orphan (no imports and no importers), which rule \"no-orphans\" forbids"
        ]
    );
}

#[test]
fn rule_config_validation_messages() {
    let dir = tmp("bad");
    write(
        &dir,
        ".skim-rules.yaml",
        "forbidden:\n  - { name: x, from: { path: a }, to: { dependencyTypes: [npm-prod] } }\n",
    );
    let err = crate::config::load_rules_config(&dir).unwrap_err();
    assert!(err.contains("forbidden.0.to.dependencyTypes.0: unknown dependency type \"npm-prod\"; use one of local, npm, npm-dev"), "{err}");
    write(
        &dir,
        ".skim-rules.yaml",
        "forbidden:\n  - { name: a, from: { orphan: true }, to: { path: x } }\n  - { name: b, from: { path: x } }\n",
    );
    let err = crate::config::load_rules_config(&dir).unwrap_err();
    assert!(err.contains("forbidden.0.to: an orphan has no imports; drop to\n  forbidden.1.to: set to, or from.orphan: true"), "{err}");
}

fn dev_project(name: &str, files: &[(&str, &str)]) -> TmpDir {
    let root = tmp(name);
    write(
        &root,
        ".skim-rules.yaml",
        &OFF.replace("devInProd: null", "devInProd: { severity: error }")
            .replace("noCircular: null", "noCircular: { severity: warning }"),
    );
    write(
        &root,
        "package.json",
        r#"{"name":"app","private":true,"dependencies":{},"devDependencies":{"ui-lib":"1","types-lib":"1"}}"#,
    );
    write(
        &root,
        "tsconfig.json",
        r#"{"compilerOptions":{"module":"ESNext","moduleResolution":"Bundler","jsx":"preserve"}}"#,
    );
    for (path, text) in files {
        write(&root, path, text);
    }
    root
}

fn dev_findings(root: &TmpDir) -> Vec<String> {
    lines(root, "dev-in-prod")
        .into_iter()
        .map(|l| l.split(' ').take(2).collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn a_devdependency_only_a_bundler_entry_reaches_is_build_only_and_a_runtime_import_still_fires() {
    let build = "import { join } from \"node:path\";\nawait Bun.build({ entrypoints: [join(import.meta.dir, \"ui\", \"main.ts\")] });\n";
    let bundled = dev_project(
        "bundled",
        &[
            ("build.ts", build),
            (
                "ui/main.ts",
                "import \"ui-lib\";\nimport { shared } from \"./shared\";\nexport const m = shared;\n",
            ),
            (
                "ui/shared.ts",
                "import \"ui-lib\";\nexport const shared = 1;\n",
            ),
            ("server.ts", "import \"ui-lib\";\nexport const s = 1;\n"),
        ],
    );
    // only server.ts runs without the bundler
    assert_eq!(dev_findings(&bundled), ["dev-in-prod server.ts:1"]);
    // a runtime module importing the bundled module makes it, and what it imports, shared: both fire again
    let shared = dev_project(
        "shared",
        &[
            ("build.ts", build),
            (
                "ui/main.ts",
                "import \"ui-lib\";\nimport { shared } from \"./shared\";\nexport const m = shared;\n",
            ),
            (
                "ui/shared.ts",
                "import \"ui-lib\";\nexport const shared = 1;\n",
            ),
            (
                "server.ts",
                "import { shared } from \"./ui/shared\";\nexport const s = shared;\n",
            ),
        ],
    );
    assert_eq!(dev_findings(&shared), ["dev-in-prod ui/shared.ts:1"]);
    // without a bundler call nothing is build-only
    let none = dev_project("nobuild", &[("ui/main.ts", "import \"ui-lib\";\n")]);
    assert_eq!(dev_findings(&none), ["dev-in-prod ui/main.ts:1"]);
    // a bundler call that marks packages external leaves its imports to the runtime: not build-only
    let external = dev_project(
        "external",
        &[
            (
                "build.ts",
                "await Bun.build({ entrypoints: [\"./ui/main.ts\"], external: [\"ui-lib\"] });\n",
            ),
            ("ui/main.ts", "import \"ui-lib\";\n"),
        ],
    );
    assert_eq!(dev_findings(&external), ["dev-in-prod ui/main.ts:1"]);
}

/// A project whose only bundler-looking script is build.ts: ui/main.ts imports ui-lib and nothing else imports it.
fn built_by(build: &str) -> Vec<String> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let name = format!(
        "built{}",
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let root = dev_project(
        &name,
        &[
            ("build.ts", build),
            ("ui/main.ts", "import \"ui-lib\";\nexport const m = 1;\n"),
        ],
    );
    dev_findings(&root)
}

#[test]
fn only_a_bundler_that_certainly_inlines_its_entries_hides_a_devdependency() {
    const HIDDEN: [&str; 0] = [];
    const FIRES: [&str; 1] = ["dev-in-prod ui/main.ts:1"];
    let cases: [(&str, &str, &[&str]); 18] = [
        (
            "bun",
            "await Bun.build({ entrypoints: [\"./ui/main.ts\"] });\n",
            &HIDDEN,
        ),
        (
            "bun bundle true",
            "await Bun.build({ entrypoints: [\"./ui/main.ts\"], bundle: true });\n",
            &HIDDEN,
        ),
        (
            "bun bundle false",
            "await Bun.build({ entrypoints: [\"./ui/main.ts\"], bundle: false });\n",
            &FIRES,
        ),
        (
            "unrelated register",
            "register({ entrypoints: [\"./ui/main.ts\"] });\n",
            &FIRES,
        ),
        (
            "shadowed Bun",
            "const Bun = { build(_o: unknown) {} };\nBun.build({ entrypoints: [\"./ui/main.ts\"] });\n",
            &FIRES,
        ),
        (
            "esbuild default does not bundle",
            "import { build } from \"esbuild\";\nawait build({ entryPoints: [\"./ui/main.ts\"] });\n",
            &FIRES,
        ),
        (
            "esbuild bundle true",
            "import { build } from \"esbuild\";\nawait build({ entryPoints: [\"./ui/main.ts\"], bundle: true });\n",
            &HIDDEN,
        ),
        (
            "esbuild namespace bundle true",
            "import * as esbuild from \"esbuild\";\nesbuild.buildSync({ entryPoints: [{ in: \"./ui/main.ts\", out: \"m\" }], bundle: true });\n",
            &HIDDEN,
        ),
        (
            "esbuild shadowed build",
            "import { build } from \"esbuild\";\nexport function run(build: (o: object) => void) { build({ entryPoints: [\"./ui/main.ts\"], bundle: true }); }\n",
            &FIRES,
        ),
        (
            "unrelated build function",
            "import { build } from \"./tool\";\nbuild({ entryPoints: [\"./ui/main.ts\"], bundle: true });\n",
            &FIRES,
        ),
        (
            "spread options",
            "const base = { external: [\"ui-lib\"] };\nawait Bun.build({ entrypoints: [\"./ui/main.ts\"], ...base });\n",
            &FIRES,
        ),
        (
            "shadowed shorthand bundle",
            "import { build } from \"esbuild\";\nconst bundle = true;\nexport function run(bundle: boolean) { build({ entryPoints: [\"./ui/main.ts\"], bundle }); }\n",
            &FIRES,
        ),
        (
            "unique const bundle",
            "import { build } from \"esbuild\";\nconst bundle = true;\nbuild({ entryPoints: [\"./ui/main.ts\"], bundle });\n",
            &HIDDEN,
        ),
        (
            "dynamic plugins",
            "import { build } from \"esbuild\";\nimport { externalize } from \"./plugins\";\nawait build({ entryPoints: [\"./ui/main.ts\"], bundle: true, plugins: [externalize()] });\n",
            &FIRES,
        ),
        (
            "ambiguous entry path",
            "const entry = \"./ui/main.ts\";\nexport function run(entry: string) { return Bun.build({ entrypoints: [entry] }); }\n",
            &FIRES,
        ),
        (
            "absWorkingDir",
            "import { build } from \"esbuild\";\nawait build({ entryPoints: [\"./ui/main.ts\"], bundle: true, absWorkingDir: \"/elsewhere\" });\n",
            &FIRES,
        ),
        (
            "known static esbuild options",
            "import { build } from \"esbuild\";\nawait build({ entryPoints: [\"./ui/main.ts\"], bundle: true, outdir: \"dist\", format: \"esm\", platform: \"browser\", minify: true });\n",
            &HIDDEN,
        ),
        (
            "dynamic bundle option",
            "await Bun.build({ entrypoints: [\"./ui/main.ts\"], bundle: process.env.BUNDLE === \"1\" });\n",
            &FIRES,
        ),
    ];
    for (label, build, want) in cases {
        assert_eq!(built_by(build), want, "{label}");
    }
}

#[test]
fn a_package_entry_that_nothing_imports_runs_without_the_bundler_and_keeps_its_imports_reported() {
    let build = "await Bun.build({ entrypoints: [\"./ui/main.ts\"] });\n";
    let root = dev_project(
        "runtimeroot",
        &[
            ("build.ts", build),
            (
                "ui/main.ts",
                "import \"ui-lib\";\nimport { shared } from \"./shared\";\nexport const m = shared;\n",
            ),
            (
                "ui/shared.ts",
                "import \"ui-lib\";\nexport const shared = 1;\n",
            ),
        ],
    );
    assert_eq!(dev_findings(&root), Vec::<String>::new());
    write(
        &root,
        "package.json",
        r#"{"name":"app","private":true,"main":"ui/main.ts","devDependencies":{"ui-lib":"1","types-lib":"1"}}"#,
    );
    assert_eq!(
        dev_findings(&root),
        ["dev-in-prod ui/main.ts:1", "dev-in-prod ui/shared.ts:1"]
    );
}

#[test]
fn a_type_only_import_of_a_devdependency_is_erased_and_a_mixed_one_is_not() {
    let root = dev_project(
        "typeonly",
        &[
            (
                "a.ts",
                "import type { T } from \"types-lib\";\nexport const a: T | null = null;\n",
            ),
            (
                "b.ts",
                "import { type T } from \"types-lib\";\nexport const b: T | null = null;\n",
            ),
            (
                "c.ts",
                "import { T, make } from \"types-lib\";\nexport const c: T = make();\n",
            ),
        ],
    );
    assert_eq!(dev_findings(&root), ["dev-in-prod c.ts:1"]);
}

fn cycle(files: &[(&str, &str)]) -> FindingFact {
    let root = dev_project("cycle", files);
    run(&root)
        .into_iter()
        .find(|f| f.rule_id == "no-circular")
        .unwrap()
}

#[test]
fn a_cycle_reports_its_runtime_and_type_only_imports_and_whether_values_alone_close_it() {
    let get = |f: &FindingFact, k: &str| f.evidence.as_object().unwrap().get(k).unwrap().to_json();
    // the back edge is a type import: the policy still flags the cycle, and the evidence says no runtime ring exists
    let erased = cycle(&[
        ("a.ts", "import { b } from \"./b\";\nexport const a = b;\n"),
        (
            "b.ts",
            "import type { a } from \"./a\";\nexport const b: typeof a | null = null;\n",
        ),
    ]);
    assert_eq!(get(&erased, "runtimeCycle"), "false");
    assert_eq!(get(&erased, "runtimeImports"), "1");
    assert_eq!(get(&erased, "typeOnlyImports"), "1");
    // a value back edge closes the ring at run time
    let runtime = cycle(&[
        (
            "a.ts",
            "import { b } from \"./b\";\nexport const a = () => b;\n",
        ),
        (
            "b.ts",
            "import { a } from \"./a\";\nexport const b = () => a;\n",
        ),
    ]);
    assert_eq!(get(&runtime, "runtimeCycle"), "true");
    assert_eq!(get(&runtime, "runtimeImports"), "2");
    assert_eq!(get(&runtime, "typeOnlyImports"), "0");
}
