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

fn mismatch(path: &str) -> String {
    match open_database(path) {
        Err(StoreError::SchemaMismatch(m)) => m,
        Err(e) => panic!("other error {e}"),
        Ok(_) => panic!("opened"),
    }
}

#[test]
fn mismatched_user_version_fails_fast() {
    let dir = TmpDir::new("store-mismatch");
    let path = dir.join("skim.db").to_string_lossy().into_owned();
    drop(open_database(&path).unwrap());
    Connection::open(&path)
        .unwrap()
        .execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_VERSION + 1))
        .unwrap();
    let m = mismatch(&path);
    assert!(
        m.contains(&format!(
            "remove {path} with its {path}-wal and {path}-shm files"
        )),
        "{m}"
    );
    assert!(!m.contains("delete the .skim directory"), "{m}");
    let older = Connection::open(&path).unwrap();
    older
        .execute_batch(&format!(
            "PRAGMA user_version = {SCHEMA_VERSION}; DROP TABLE refs;"
        ))
        .unwrap();
    drop(older);
    assert!(mismatch(&path).contains("lacks table(s) refs"));
    let other = dir.join("other.db").to_string_lossy().into_owned();
    drop(open_database(&other).unwrap());
    Connection::open(&other)
        .unwrap()
        .execute_batch("ALTER TABLE edges DROP COLUMN dependency_types")
        .unwrap();
    assert!(mismatch(&other).contains("table(s) edges have other columns"));
    let unindexed = dir.join("unindexed.db").to_string_lossy().into_owned();
    drop(open_database(&unindexed).unwrap());
    Connection::open(&unindexed)
        .unwrap()
        .execute_batch("DROP INDEX refs_from")
        .unwrap();
    assert!(mismatch(&unindexed).contains("other SQLite indexes or triggers"));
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
fn an_index_without_the_search_tables_fails_closed() {
    let dir = TmpDir::new("store-search-schema");
    for table in ["symbol_text", "symbol_rank"] {
        let path = dir
            .join(format!("{table}.db"))
            .to_string_lossy()
            .into_owned();
        drop(open_database(&path).unwrap());
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!("DROP TABLE {table}"))
            .unwrap();
        let m = mismatch(&path);
        assert!(
            m.contains(&format!("lacks table(s) {table}"))
                && m.contains(&format!("remove {path} with its {path}-wal")),
            "{m}"
        );
    }
}

#[test]
fn foreign_view_only_and_extra_table_databases_fail_closed() {
    let dir = TmpDir::new("store-foreign");
    let view_only = dir.join("view-only.db").to_string_lossy().into_owned();
    Connection::open(&view_only)
        .unwrap()
        .execute_batch("CREATE VIEW foreign_v AS SELECT 1 AS x;")
        .unwrap();
    assert!(mismatch(&view_only).contains("does not match skim schema version"));
    // A view-only foreign DB must not have skim's tables injected into it.
    let tables: i64 = Connection::open(&view_only)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0);

    let extra = dir.join("extra-table.db").to_string_lossy().into_owned();
    drop(open_database(&extra).unwrap());
    Connection::open(&extra)
        .unwrap()
        .execute_batch("CREATE TABLE stray (id TEXT);")
        .unwrap();
    assert!(mismatch(&extra).contains("schema differs"));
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
    assert_eq!(rw_timeout, 5000);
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
