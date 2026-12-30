use super::*;
use crate::tmpdir::TmpDir;

fn prov(file: &str) -> Provenance {
    Provenance {
        source: "ast".into(),
        file: file.into(),
        start_line: 3,
        end_line: 3,
        confidence: 1.0,
        detail: "call".into(),
    }
}
const SAVE: &str = "src/db.ts#saveOrder";
const ROUTE: &str = "src/routes/orders.ts#createOrder";
const RANGE: Range = Range {
    start_line: 1,
    start_col: 1,
    end_line: 5,
    end_col: 2,
};

fn sym(
    id: &str,
    kind: &str,
    name: &str,
    file: &str,
    exported: bool,
    sig: &str,
    h: &str,
    dec: &[&str],
) -> SymbolFact {
    SymbolFact {
        id: id.into(),
        kind: kind.into(),
        name: name.into(),
        file: file.into(),
        range: RANGE,
        exported,
        signature: sig.into(),
        body_hash: h.into(),
        decorators: dec.iter().map(|s| s.to_string()).collect(),
        concealed: String::new(),
    }
}

/// One small fact set written through the store.
fn write_facts(store: &Store) {
    store
        .transaction(|| -> Result<()> {
            store.upsert_project(&ProjectFact {
                name: "".into(),
                path: ".".into(),
            })?;
            for (p, c, m) in [
                ("src/db.ts", "c1", "m1"),
                ("src/routes/orders.ts", "c2", "m2"),
            ] {
                store.upsert_file(&FileFact {
                    path: p.into(),
                    project: "".into(),
                    language: "typescript".into(),
                    content_hash: c.into(),
                    merkle_hash: m.into(),
                    secrets: false,
                    concealed: false,
                })?;
            }
            store.upsert_symbols(&[(
                &sym(
                    &module_id("src/db.ts"),
                    "module",
                    "<module>",
                    "src/db.ts",
                    false,
                    "",
                    "h0",
                    &[],
                ),
                "",
            )])?;
            store.upsert_symbols(&[(
                &sym(
                    SAVE,
                    "function",
                    "saveOrder",
                    "src/db.ts",
                    true,
                    "(o: Order) => Promise<void>",
                    "h1",
                    &[],
                ),
                "",
            )])?;
            store.upsert_symbols(&[(
                &sym(
                    ROUTE,
                    "route-handler",
                    "createOrder",
                    "src/routes/orders.ts",
                    false,
                    "",
                    "h2",
                    &[],
                ),
                "",
            )])?;
            store.upsert_edge(&EdgeFact {
                from_id: ROUTE.into(),
                to_id: SAVE.into(),
                kind: "calls".into(),
                dependency_types: None,
                provenance: prov("src/routes/orders.ts"),
            })?;
            store.upsert_edge(&EdgeFact {
                from_id: SAVE.into(),
                to_id: "ext:prisma-lite#create".into(),
                kind: "calls".into(),
                dependency_types: None,
                provenance: prov("src/db.ts"),
            })?;
            store.upsert_effect(&EffectFact {
                symbol_id: SAVE.into(),
                kind: "db-write".into(),
                target: "order".into(),
                operation: "insert".into(),
                idempotent: false,
                columns: vec![],
                call_site: Range {
                    start_line: 3,
                    start_col: 3,
                    end_line: 3,
                    end_col: 30,
                },
                provenance: prov("src/db.ts"),
            })?;
            store.upsert_entry_point(&EntryPointFact {
                symbol_id: ROUTE.into(),
                kind: "http".into(),
                retryable: false,
                detail: "POST /orders".into(),
                provenance: prov("src/routes/orders.ts"),
            })?;
            let location = Location {
                file: "src/routes/orders.ts".into(),
                start_line: 1,
                end_line: 5,
            };
            let id = finding_id("idempotency", &location, &[SAVE.into(), ROUTE.into()]);
            let evidence = js::parse_json(&format!(
                "{{\"path\":[{},{}]}}",
                js::quote(ROUTE),
                js::quote(SAVE)
            ))
            .unwrap();
            store.upsert_finding(&FindingFact {
                id: id.clone(),
                rule_id: "idempotency".into(),
                severity: "error".into(),
                message: "unguarded write".into(),
                location,
                evidence,
            })?;
            store.upsert_verdict(&VerdictFact {
                finding_id: id,
                input_hash: "h".into(),
                model: "m".into(),
                verdict: "confirmed".into(),
                probability: 0.9,
            })
        })
        .unwrap();
}

fn dump(store: &Store) -> String {
    store.dump().unwrap().to_json()
}

fn table(store: &Store, t: &str) -> Vec<Value> {
    store
        .dump()
        .unwrap()
        .as_object()
        .unwrap()
        .get(t)
        .unwrap()
        .as_array()
        .unwrap()
        .to_vec()
}

fn col(rows: &[Value], c: &str) -> Vec<String> {
    rows.iter()
        .map(|r| js::to_display(r.as_object().unwrap().get(c).unwrap()))
        .collect()
}

#[test]
fn upserting_the_same_facts_twice_leaves_identical_rows() {
    let store = open_database(":memory:").unwrap();
    write_facts(&store);
    let first = dump(&store);
    write_facts(&store);
    assert_eq!(dump(&store), first);
    assert_eq!(table(&store, "symbols").len(), 3);
    assert_eq!(table(&store, "edges").len(), 2);
    assert_eq!(table(&store, "effects").len(), 1);
    assert_eq!(
        store
            .edges_to(SAVE, None)
            .unwrap()
            .iter()
            .map(|e| e.from_id.clone())
            .collect::<Vec<_>>(),
        [ROUTE]
    );
    assert_eq!(
        store.effects_of(SAVE).unwrap()[0].provenance,
        prov("src/db.ts")
    );
}

#[test]
fn delete_facts_for_file_cascades() {
    let store = open_database(":memory:").unwrap();
    write_facts(&store);
    store.delete_facts_for_file("src/db.ts").unwrap();
    assert_eq!(
        col(&table(&store, "files"), "path"),
        ["src/routes/orders.ts"]
    );
    assert_eq!(col(&table(&store, "symbols"), "id"), [ROUTE]);
    let edges = table(&store, "edges");
    assert_eq!(
        (col(&edges, "from_id"), col(&edges, "to_id")),
        (vec![ROUTE.to_string()], vec![SAVE.to_string()])
    );
    assert!(table(&store, "effects").is_empty());
    assert_eq!(table(&store, "entry_points").len(), 1);
}

#[test]
fn delete_facts_for_file_removes_derived_facts_on_other_files_symbols() {
    let store = open_database(":memory:").unwrap();
    write_facts(&store);
    store
        .upsert_entry_point(&EntryPointFact {
            symbol_id: SAVE.into(),
            kind: "http".into(),
            retryable: false,
            detail: "POST /save".into(),
            provenance: prov("src/routes/orders.ts"),
        })
        .unwrap();
    store
        .upsert_edge(&EdgeFact {
            from_id: SAVE.into(),
            to_id: "src/iface.ts#Repo.save".into(),
            kind: "overrides".into(),
            dependency_types: None,
            provenance: prov("src/routes/orders.ts"),
        })
        .unwrap();
    store.delete_facts_for_file("src/routes/orders.ts").unwrap();
    assert!(store.list_entry_points().unwrap().is_empty());
    assert!(store.list_edges(Some("overrides")).unwrap().is_empty());
    assert_eq!(store.get_symbol(SAVE).unwrap().unwrap().id, SAVE);
}

#[test]
fn a_failing_transaction_leaves_previous_facts_intact() {
    let store = open_database(":memory:").unwrap();
    write_facts(&store);
    let before = dump(&store);
    let r: std::result::Result<(), StoreError> = store.transaction(|| {
        store.delete_facts_for_file("src/db.ts")?;
        Err(StoreError::Io("crash".into()))
    });
    assert_eq!(r.unwrap_err().to_string(), "crash");
    assert_eq!(dump(&store), before);
}

fn refused(path: &str) -> String {
    match open_database(path) {
        Err(StoreError::NotOurs(m)) => m,
        Err(e) => panic!("other error {e}"),
        Ok(_) => panic!("opened"),
    }
}

/// An index with facts as an earlier build left it: entry points without the registering file in their key.
fn older_index(path: &str) {
    let ddl = DDL.replace(
        "(symbol_id, kind, detail, prov_file)",
        "(symbol_id, kind, detail)",
    );
    assert_ne!(ddl, DDL);
    let db = Connection::open(path).unwrap();
    db.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))
        .unwrap();
    db.execute_batch(&ddl).unwrap();
    db.execute_batch(
        "INSERT INTO projects VALUES ('', '.'); INSERT INTO files VALUES ('a.go', '', 'go', 'c', 'm', 0, 0);
         INSERT INTO symbols VALUES ('a.go#A', 'function', 'A', 'a.go', 1, 0, 1, 1, 1, 'OldFactOfAnotherBuild', '', '', '');
         INSERT INTO entry_points VALUES ('a.go#A', 'http', 0, '/a', 'syntax', 'a.go', 1, 1, 1, '');
         INSERT INTO meta VALUES ('generation', '7'), ('links', 'old');",
    )
    .unwrap();
}

fn is_new_and_empty(store: &Store) {
    assert_eq!(master_of(&store.db).unwrap(), expected_master());
    for (table, rows) in store.counts().unwrap() {
        assert_eq!(rows, 0, "{table}");
    }
    let on: i64 = store
        .db
        .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
        .unwrap();
    assert_eq!(on, 1);
}

#[test]
fn an_index_of_another_build_is_emptied_for_this_one() {
    let dir = TmpDir::new("store-other-build");
    for (name, change) in [
        ("older-key", ""),
        ("version", "PRAGMA user_version = 2;"),
        (
            "no-table",
            "DROP TABLE refs; DROP TABLE symbol_text; DROP TABLE symbol_rank;",
        ),
        ("no-meta", "DROP TABLE meta;"),
        (
            "no-column",
            "ALTER TABLE edges DROP COLUMN dependency_types;",
        ),
        ("no-index", "DROP INDEX refs_from;"),
    ] {
        let path = dir.join(name).to_string_lossy().into_owned();
        older_index(&path);
        Connection::open(&path)
            .unwrap()
            .execute_batch(change)
            .unwrap();
        assert!(
            matches!(open_readonly(&path), Err(StoreError::NotOurs(_))),
            "{name}"
        );
        let store = open_database(&path).unwrap();
        is_new_and_empty(&store);
        // not even in free pages or the log, which an open index keeps
        for file in [path.clone(), format!("{path}-wal")] {
            let bytes = std::fs::read(&file).unwrap_or_default();
            assert!(
                !String::from_utf8_lossy(&bytes).contains("OldFactOfAnotherBuild"),
                "{name}: {file}"
            );
        }
        // the counter goes on: a process that still holds answers of the old index never meets its number again
        let generation = store.meta("generation").unwrap();
        assert_eq!(
            generation.as_deref(),
            (name != "no-meta").then_some("7"),
            "{name}"
        );
        assert_eq!(store.meta("links").unwrap(), None);
    }
}

#[test]
fn an_older_index_opened_by_several_at_once_is_replaced_once() {
    let dir = TmpDir::new("store-at-once");
    for round in 0..10 {
        let path = dir
            .join(format!("{round}.db"))
            .to_string_lossy()
            .into_owned();
        older_index(&path);
        // a process of the earlier build still reads a snapshot of it
        let old = Connection::open(&path).unwrap();
        let entries = || -> i64 {
            old.query_row("SELECT count(*) FROM entry_points", [], |r| r.get(0))
                .unwrap()
        };
        old.execute_batch("BEGIN").unwrap();
        assert_eq!(entries(), 1);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let store = open_database(&path).unwrap();
                    let project = ProjectFact {
                        name: format!("{:?}", std::thread::current().id()),
                        path: ".".into(),
                    };
                    store.upsert_project(&project).unwrap();
                });
            }
        });
        assert_eq!(entries(), 1, "the snapshot stays whole");
        old.execute_batch("COMMIT").unwrap();
        assert_eq!(entries(), 0);
        let store = open_database(&path).unwrap();
        assert_eq!(
            store.list_projects().unwrap().len(),
            4,
            "no opening emptied what another wrote"
        );
    }
}

#[test]
fn reopening_a_v1_database_keeps_its_facts() {
    let dir = TmpDir::new("store-reopen");
    let path = dir.join("skim.db").to_string_lossy().into_owned();
    let store = open_database(&path).unwrap();
    write_facts(&store);
    let before = dump(&store);
    drop(store);
    assert_eq!(dump(&open_database(&path).unwrap()), before);
}

/// The reference's dump and reads of one fact set (tests/fixtures/store-dump.json from bun:sqlite).
#[test]
fn dump_and_reads_match_reference() {
    let want = js::parse_json(include_str!("../../tests/fixtures/store-dump.json")).unwrap();
    let want = want.as_object().unwrap();
    let store = open_database(":memory:").unwrap();
    let p = |file: &str| prov(file);
    store
        .transaction(|| -> Result<()> {
            store.upsert_project(&ProjectFact {
                name: "".into(),
                path: ".".into(),
            })?;
            for (pth, c, m) in [
                ("src/db.ts", "c1", "m1"),
                ("src/routes/orders.ts", "c2", "m2"),
            ] {
                store.upsert_file(&FileFact {
                    path: pth.into(),
                    project: "".into(),
                    language: "typescript".into(),
                    content_hash: c.into(),
                    merkle_hash: m.into(),
                    secrets: false,
                    concealed: false,
                })?;
            }
            store.upsert_symbols(&[(
                &sym(
                    &module_id("src/db.ts"),
                    "module",
                    "<module>",
                    "src/db.ts",
                    false,
                    "",
                    "h0",
                    &[],
                ),
                "",
            )])?;
            store.upsert_symbols(&[(
                &sym(
                    SAVE,
                    "function",
                    "saveOrder",
                    "src/db.ts",
                    true,
                    "(o: Order) => Promise<void>",
                    "h1",
                    &["A", "b.c"],
                ),
                "",
            )])?;
            store.upsert_symbols(&[(
                &sym(
                    ROUTE,
                    "route-handler",
                    "createOrder",
                    "src/routes/orders.ts",
                    false,
                    "",
                    "h2",
                    &[],
                ),
                "",
            )])?;
            store.upsert_edge(&EdgeFact {
                from_id: ROUTE.into(),
                to_id: SAVE.into(),
                kind: "calls".into(),
                dependency_types: None,
                provenance: Provenance {
                    confidence: 0.5,
                    ..p("src/routes/orders.ts")
                },
            })?;
            store.upsert_edge(&EdgeFact {
                from_id: SAVE.into(),
                to_id: "ext:prisma-lite#create".into(),
                kind: "imports".into(),
                dependency_types: Some(vec!["npm".into(), "type-only".into()]),
                provenance: p("src/db.ts"),
            })?;
            store.upsert_effect(&EffectFact {
                symbol_id: SAVE.into(),
                kind: "db-write".into(),
                target: "order".into(),
                operation: "insert".into(),
                idempotent: false,
                columns: vec!["a".into(), "b".into()],
                call_site: Range {
                    start_line: 3,
                    start_col: 3,
                    end_line: 3,
                    end_col: 30,
                },
                provenance: p("src/db.ts"),
            })?;
            store.upsert_entry_point(&EntryPointFact {
                symbol_id: ROUTE.into(),
                kind: "http".into(),
                retryable: true,
                detail: "POST /orders".into(),
                provenance: p("src/routes/orders.ts"),
            })?;
            store.upsert_ref(&RefFact {
                from_id: ROUTE.into(),
                to_id: SAVE.into(),
                kind: "call".into(),
                range: Range {
                    start_line: 2,
                    start_col: 4,
                    end_line: 2,
                    end_col: 13,
                },
                provenance: Provenance {
                    source: "type".into(),
                    ..p("src/routes/orders.ts")
                },
            })?;
            let location = Location {
                file: "src/routes/orders.ts".into(),
                start_line: 1,
                end_line: 5,
            };
            let id = finding_id(
                "idempotency",
                &location,
                &[SAVE.into(), ROUTE.into(), SAVE.into()],
            );
            let evidence = js::parse_json(&format!(
                "{{\"path\":[{},{}],\"n\":1.5,\"z\":null}}",
                js::quote(ROUTE),
                js::quote(SAVE)
            ))
            .unwrap();
            store.upsert_finding(&FindingFact {
                id: id.clone(),
                rule_id: "idempotency".into(),
                severity: "error".into(),
                message: "unguarded write".into(),
                location,
                evidence,
            })?;
            store.upsert_verdict(&VerdictFact {
                finding_id: id,
                input_hash: "h".into(),
                model: "m".into(),
                verdict: "confirmed".into(),
                probability: 0.9,
            })?;
            store.replace_links(
                &[
                    ServiceFact {
                        name: "api".into(),
                        dir: "".into(),
                        manifest: "package.json".into(),
                        component: Some(ComponentFact {
                            owner: "group:x".into(),
                            system: "s".into(),
                            lifecycle: "prod".into(),
                            provides_apis: vec!["a".into(), "b".into()],
                            consumes_apis: vec![],
                            provenance: Provenance {
                                source: "declaration".into(),
                                ..p("catalog-info.yaml")
                            },
                        }),
                    },
                    ServiceFact {
                        name: "w".into(),
                        dir: "w/".into(),
                        manifest: "".into(),
                        component: None,
                    },
                ],
                &[RouteFact {
                    service: "api".into(),
                    method: "POST".into(),
                    path: "/orders".into(),
                    handler_id: ROUTE.into(),
                    api: "".into(),
                    deprecated: false,
                    schema_hash: "".into(),
                    provenance: Provenance {
                        source: "type".into(),
                        ..p("src/routes/orders.ts")
                    },
                }],
                &[EdgeFact {
                    from_id: SAVE.into(),
                    to_id: "route:api POST /orders".into(),
                    kind: "calls-route".into(),
                    dependency_types: None,
                    provenance: p("src/db.ts"),
                }],
            )
        })
        .unwrap();
    assert_eq!(
        store.dump().unwrap().to_json(),
        want.get("dump").unwrap().to_json()
    );
    let lim = |(s, t): (Vec<SymbolFact>, i64)| {
        format!(
            "{{\"symbols\":[{}],\"total\":{t}}}",
            s.iter()
                .map(|x| x.to_js().to_json())
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    assert_eq!(
        lim(store.search_symbols("order", "", 10).unwrap()),
        want.get("search").unwrap().to_json()
    );
    assert_eq!(
        lim(store.symbols_named("saveOrder", "src", 10).unwrap()),
        want.get("named").unwrap().to_json()
    );
    assert_eq!(
        store
            .symbol_at("src/db.ts", 2, 3)
            .unwrap()
            .unwrap()
            .to_js()
            .to_json(),
        want.get("at").unwrap().to_json()
    );
    let et = Value::Array(
        store
            .edges_to(SAVE, Some(&["calls"]))
            .unwrap()
            .iter()
            .map(EdgeFact::to_js)
            .collect(),
    );
    assert_eq!(et.to_json(), want.get("edgesTo").unwrap().to_json());
    let sv = Value::Array(
        store
            .list_services()
            .unwrap()
            .iter()
            .map(ServiceFact::to_js)
            .collect(),
    );
    assert_eq!(sv.to_json(), want.get("services").unwrap().to_json());
    let counts = Value::Object(
        store
            .counts()
            .unwrap()
            .into_iter()
            .map(|(k, v)| (k.to_string(), Value::Number(v as f64)))
            .collect(),
    );
    assert_eq!(counts.to_json(), want.get("counts").unwrap().to_json());
}

#[test]
fn a_database_that_is_not_only_a_skim_index_is_refused_and_unchanged() {
    let dir = TmpDir::new("store-foreign");
    let ours = DDL;
    for (name, sql) in [
        ("view", "CREATE VIEW foreign_v AS SELECT 1 AS x;".to_string()),
        ("same-names", "CREATE TABLE files (path TEXT); CREATE TABLE symbols (id TEXT); CREATE TABLE edges (a TEXT); PRAGMA user_version = 1;".to_string()),
        ("stray-table", format!("{ours} CREATE TABLE stray (id TEXT);")),
        ("statistics", format!("{ours} ANALYZE; DROP INDEX refs_from;")),
        ("left-over", format!("{ours} CREATE TABLE symbol_text_more (id TEXT);")),
        ("stray-view", format!("{ours} CREATE VIEW stray AS SELECT 1 AS x;")),
        ("no-version", format!("{ours} PRAGMA user_version = 0;")),
    ] {
        let path = dir.join(name).to_string_lossy().into_owned();
        Connection::open(&path).unwrap().execute_batch(&sql).unwrap();
        let before = std::fs::read(&path).unwrap();
        let m = refused(&path);
        assert!(m.contains(&path) && m.contains("move it away"), "{name}: {m}");
        assert_eq!(std::fs::read(&path).unwrap(), before, "{name}");
    }
    let text = dir.join("text").to_string_lossy().into_owned();
    std::fs::write(
        &text,
        "not a database, but longer than the header of one\n".repeat(9),
    )
    .unwrap();
    let before = std::fs::read(&text).unwrap();
    assert!(open_database(&text).is_err());
    assert_eq!(std::fs::read(&text).unwrap(), before);
}

#[test]
fn open_database_and_open_readonly_set_busy_timeout_and_reject_symlinks() {
    let dir = TmpDir::new("store-open-flags");
    let real = dir.join("real.db");
    let real_s = real.to_string_lossy().into_owned();
    let store = open_database(&real_s).unwrap();
    let rw_timeout: i64 = store
        .db
        .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        rw_timeout, 0,
        "a writer waits by its own handler (patience)"
    );
    let ro = open_readonly(&real_s).unwrap().unwrap();
    let ro_timeout: i64 = ro
        .db
        .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ro_timeout, 5000);
    let reader = store.reader().unwrap().unwrap();
    let reader_timeout: i64 = reader
        .db
        .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
        .unwrap();
    assert_eq!(reader_timeout, 5000);

    #[cfg(unix)]
    {
        let link = dir.join("link.db");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let link_s = link.to_string_lossy().into_owned();
        assert!(
            open_database(&link_s).is_err(),
            "open_database must reject symlink"
        );
        assert!(
            open_readonly(&link_s).is_err(),
            "open_readonly must reject symlink"
        );
    }
}

/// A workspace whose .skim/skim.db holds the given schema and rows enough for many pages.
fn workspace_index(dir: &TmpDir, name: &str, ddl: &str) -> (String, std::path::PathBuf) {
    let root = dir.join(name);
    std::fs::create_dir_all(root.join(SKIM_DIR)).unwrap();
    let file = root.join(SKIM_DIR).join("skim.db");
    let db = Connection::open(&file).unwrap();
    db.execute_batch(ddl).unwrap();
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
         INSERT INTO meta SELECT 'key' || i, 'value' || i FROM n; INSERT INTO meta VALUES ('generation', '7');",
    )
    .unwrap();
    (root.to_string_lossy().into_owned(), file)
}

fn overwrite(file: &Path, at: u64, bytes: &[u8]) {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::options().write(true).open(file).unwrap();
    f.seek(SeekFrom::Start(at)).unwrap();
    f.write_all(bytes).unwrap();
}

/// Pages that hold the list of tables of these files, and more.
const TABLE_LIST: u64 = 64 * 4096;

/// Overwrites the pages behind the list of tables, which hold rows.
fn damage_rows(file: &Path) {
    let len = std::fs::metadata(file).unwrap().len();
    overwrite(file, TABLE_LIST, &vec![0xa5; (len - TABLE_LIST) as usize]);
}

fn cut(file: &Path, len: u64) {
    let f = std::fs::File::options().write(true).open(file).unwrap();
    f.set_len(len).unwrap();
}

#[test]
fn a_damaged_index_is_replaced_in_place_and_counts_on() {
    let dir = TmpDir::new("store-damaged");
    let older = DDL.replace(
        "(symbol_id, kind, detail, prov_file)",
        "(symbol_id, kind, detail)",
    );
    let shorter = |f: &Path| cut(f, TABLE_LIST + 100);
    type Harm<'a> = &'a dyn Fn(&Path);
    for (name, ddl, harm) in [
        ("rows", DDL, &damage_rows as Harm),
        ("cut", DDL, &shorter as Harm),
        ("older-build", older.as_str(), &damage_rows as Harm),
    ] {
        let (root, file) = workspace_index(&dir, name, ddl);
        assert!(Repair::begin(&root).unwrap().is_none(), "{name}: sound");
        harm(&file);
        let inode = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&file).unwrap());
        let repair = Repair::begin(&root).unwrap().expect("damaged");
        let dead = file.with_file_name("skim.db.4242-0.partial");
        std::fs::write(&dead, "left by a dead process").unwrap();
        let other = file.with_file_name("skim.db.mine.partial");
        std::fs::write(&other, "not ours").unwrap();
        repair
            .replace(|new| {
                new.upsert_project(&ProjectFact {
                    name: "new".into(),
                    path: ".".into(),
                })
                .map_err(|e| e.to_string())?;
                Ok(new)
            })
            .unwrap();
        assert!(!dead.exists() && other.exists());
        let store = open(&root).unwrap();
        assert!(!store.is_damaged().unwrap());
        assert_eq!(store.list_projects().unwrap().len(), 1);
        // the counter goes on where it can still be read, and else from the clock: never back
        let generation: u64 = store.meta("generation").unwrap().unwrap().parse().unwrap();
        assert!(
            generation == 8 || generation > 1_700_000_000,
            "{generation}"
        );
        assert_eq!(
            std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&file).unwrap()),
            inode,
            "the same file: its log can never lie beside another one"
        );
    }
}

#[test]
fn a_replacement_that_fails_leaves_the_damaged_file() {
    let dir = TmpDir::new("store-damaged-fails");
    let (root, file) = workspace_index(&dir, "w", DDL);
    damage_rows(&file);
    let before = std::fs::read(&file).unwrap();
    let e = Repair::begin(&root)
        .unwrap()
        .unwrap()
        .replace(|_| Err("database or disk is full".into()))
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("skim.db") && e.contains("disk is full") && e.contains("left as it is"),
        "{e}"
    );
    assert_eq!(std::fs::read(&file).unwrap(), before);
    assert_eq!(std::fs::read_dir(dir.join("w/.skim")).unwrap().count(), 1);
}

#[test]
fn a_damaged_file_that_may_not_be_ours_is_refused_and_unchanged() {
    let dir = TmpDir::new("store-damaged-foreign");
    let meta = "CREATE TABLE meta (key TEXT, value TEXT); PRAGMA user_version = 1;";
    let borrowed = format!(
        "{meta} CREATE TABLE files (path TEXT); CREATE TABLE symbols (id TEXT); CREATE TABLE edges (a TEXT);"
    );
    let stray = format!("{DDL} CREATE TABLE stray (id TEXT);");
    let header = |f: &Path| overwrite(f, 0, &[0xa5; 100]);
    let tables = |f: &Path| overwrite(f, 100, &[0xa5; 3000]);
    let short = |f: &Path| cut(f, 8 * 4096);
    // every copy of the entry, as the page that was split keeps an unused one
    let list = |f: &Path| {
        let bytes = std::fs::read(f).unwrap();
        let entry = b"CREATE TABLE check_cache (";
        for (at, _) in bytes
            .windows(entry.len())
            .enumerate()
            .filter(|(_, w)| w == entry)
        {
            overwrite(f, at as u64 + 25, b"%");
        }
    };
    type Harm<'a> = &'a dyn Fn(&Path);
    for (name, ddl, harm) in [
        ("foreign", meta, &damage_rows as Harm),
        ("borrowed-names", &borrowed, &damage_rows as Harm),
        ("stray-table", &stray, &damage_rows as Harm),
        ("no-header", DDL, &header as Harm),
        ("no-table-list", DDL, &tables as Harm),
        ("cut-short", DDL, &short as Harm),
        ("changed-list", DDL, &list as Harm),
    ] {
        let (root, file) = workspace_index(&dir, name, ddl);
        harm(&file);
        let before = std::fs::read(&file).unwrap();
        let e = match Repair::begin(&root) {
            Err(e) => e.to_string(),
            Ok(r) => panic!("{name}: accepted, damaged: {}", r.is_some()),
        };
        assert!(
            e.contains("skim.db") && e.contains("move it away"),
            "{name}: {e}"
        );
        assert_eq!(std::fs::read(&file).unwrap(), before, "{name}");
    }
}

/// The file may come with a project from anyone: SQL in its list of tables must never run.
#[test]
fn no_text_in_the_list_of_tables_of_a_damaged_index_is_run() {
    let dir = TmpDir::new("store-damaged-sql");
    let made = dir.join("made.db");
    let victim = dir.join("victim.db");
    Connection::open(&victim)
        .unwrap()
        .execute_batch("CREATE TABLE kept (a); INSERT INTO kept VALUES (1);")
        .unwrap();
    let victim_before = std::fs::read(&victim).unwrap();
    let (new, old) = (made.display(), victim.display());
    let attach = format!("ATTACH '{new}' AS a; CREATE TABLE a.t (x); DETACH a");
    let change = format!("ATTACH '{old}' AS a; DROP TABLE a.kept; DETACH a");
    let vacuum = format!("VACUUM INTO '{new}'");
    let mut n = 0;
    // an entry of each kind, in an index of this build and of another one
    for (kind, name, create) in [
        ("table", "check_cache", "CREATE TABLE check_cache (a)"),
        (
            "index",
            "findings_rule",
            "CREATE INDEX findings_rule ON findings(rule_id)",
        ),
        (
            "trigger",
            "symbols_search_delete",
            "CREATE TRIGGER symbols_search_delete AFTER DELETE ON symbols BEGIN SELECT 1; END",
        ),
    ] {
        for sql in [&attach, &change, &vacuum] {
            for text in [sql.clone(), format!("{create}; {sql}")] {
                for version in ["", "PRAGMA user_version = 1;"] {
                    n += 1;
                    let case = format!("{kind} {n}: {text} {version}");
                    let (root, file) = workspace_index(&dir, &format!("w{n}"), DDL);
                    let db = Connection::open(&file).unwrap();
                    db.execute_batch(&format!("{version} PRAGMA writable_schema = ON"))
                        .unwrap();
                    let changed = db
                        .execute(
                            "UPDATE sqlite_master SET sql = ?1 WHERE type = ?2 AND name = ?3",
                            [&text, kind, name],
                        )
                        .unwrap();
                    assert_eq!(changed, 1, "{case}");
                    drop(db);
                    damage_rows(&file);
                    let before = std::fs::read(&file).unwrap();
                    let refused = match Repair::begin(&root) {
                        Err(e) => e.to_string().contains("move it away"),
                        Ok(_) => false,
                    };
                    assert!(!made.exists(), "{case}: made a file");
                    assert_eq!(std::fs::read(&victim).unwrap(), victim_before, "{case}");
                    assert!(refused, "{case}: not refused");
                    assert_eq!(std::fs::read(&file).unwrap(), before, "{case}");
                }
            }
        }
    }
}

#[test]
fn only_reports_of_a_damaged_index_start_a_check() {
    for message in [
        "database or disk is full",
        "disk I/O error",
        "attempt to write a readonly database",
        "database is locked",
        "vectors.db: database disk image is malformed",
    ] {
        assert!(!reports_damage(message), "{message}");
    }
    assert!(reports_damage("database disk image is malformed"));
    let told = |code, words: &str| {
        let e = rusqlite::Error::SqliteFailure(ffi::Error::new(code), Some(words.into()));
        reports_damage(&StoreError::from(e).to_string())
    };
    assert!(told(
        ffi::SQLITE_CORRUPT,
        "vtable constructor failed: symbol_text"
    ));
    assert!(told(ffi::SQLITE_CORRUPT_VTAB, "fts5: corruption found"));
    assert!(!told(
        ffi::SQLITE_ERROR,
        "vtable constructor failed: symbol_text"
    ));
    assert!(!told(ffi::SQLITE_FULL, "database or disk is full"));
    for name in [
        "skim.db",
        "skim.db-wal",
        "skim.db.partial",
        "skim.db.1-x.partial",
        "skim.db.1-0.partial.bak",
    ] {
        assert!(!is_partial(name), "{name}");
    }
    assert!(is_partial("skim.db.1-0.partial-wal"));
}

#[test]
fn a_writer_waits_for_another_only_so_long_and_says_why() {
    let dir = TmpDir::new("store-busy");
    let path = dir.join("i.db").to_string_lossy().into_owned();
    let mut store = open_database(&path).unwrap();
    let holder = Connection::open(&path).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    store
        .db
        .busy_handler(Some(patience(Duration::from_millis(300))))
        .unwrap();
    let started = Instant::now();
    let e = store
        .write_transaction(|| Ok::<_, StoreError>(()))
        .unwrap_err();
    assert!(matches!(e, StoreError::Busy), "{e}");
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(300) && waited < Duration::from_secs(3),
        "{waited:?}"
    );
}

/// A database that gets its tables while it is looked at is empty or a skim index, never someone else's.
#[test]
fn a_new_index_is_not_taken_for_a_foreign_database() {
    let dir = TmpDir::new("store-new-race");
    for i in 0..200 {
        let path = dir.join(format!("{i}.db")).to_string_lossy().into_owned();
        let maker = Connection::open(&path).unwrap();
        maker
            .query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))
            .unwrap();
        let looker = Connection::open(&path).unwrap();
        let making = std::thread::spawn(move || {
            maker
                .execute_batch(&format!("BEGIN IMMEDIATE; {DDL}; COMMIT"))
                .unwrap();
        });
        while !making.is_finished() {
            assert!(schema_of(&looker).unwrap() != Schema::Foreign, "round {i}");
        }
        making.join().unwrap();
        assert!(schema_of(&looker).unwrap() == Schema::Current);
    }
}

/// SQLite does not wait by itself to give a file its log while another process writes to it.
#[test]
fn a_new_index_waits_for_the_process_that_makes_it() {
    let dir = TmpDir::new("store-new-busy");
    let path = dir.join("i.db").to_string_lossy().into_owned();
    let holder = Connection::open(&path).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut other = Connection::open(&path).unwrap();
    let started = Instant::now();
    let e = use_log(&mut other, &path, Duration::from_millis(300));
    assert!(matches!(e, Err(StoreError::Busy)));
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(300) && waited < Duration::from_secs(3),
        "{waited:?}"
    );
    for (sql, ours) in [
        ("COMMIT", true),
        ("CREATE TABLE notes (body TEXT); COMMIT", false),
    ] {
        let path = dir
            .join(format!("{ours}.db"))
            .to_string_lossy()
            .into_owned();
        let holder = Connection::open(&path).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let at = path.clone();
        let opening = std::thread::spawn(move || open_database(&at).map(|_| ()));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!opening.is_finished(), "it waits");
        holder.execute_batch(sql).unwrap();
        let made = std::fs::read(&path).unwrap();
        let opened = opening.join().unwrap();
        if ours {
            opened.unwrap();
        } else {
            assert!(matches!(opened, Err(StoreError::NotOurs(_))), "{opened:?}");
            assert_eq!(std::fs::read(&path).unwrap(), made);
        }
    }
}

/// Clearing a note after the commit neither waits for a writer nor fails: the note stays for the next run.
#[test]
fn a_note_waits_for_no_writer() {
    let dir = TmpDir::new("store-note");
    let path = dir.join("skim.db").to_string_lossy().into_owned();
    let store = open_database(&path).unwrap();
    store.note_old_pages().unwrap();
    let other = Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = std::time::Instant::now();
    store.remove_old_pages();
    store.note_done("revisions", "1");
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    assert!(store.meta("old_pages").unwrap().is_some());
    assert_eq!(store.meta("revisions").unwrap(), None);
    other.execute_batch("ROLLBACK").unwrap();
    store.remove_old_pages();
    store.note_done("revisions", "1");
    assert_eq!(store.meta("old_pages").unwrap(), None);
    assert_eq!(store.meta("revisions").unwrap().as_deref(), Some("1"));
}
