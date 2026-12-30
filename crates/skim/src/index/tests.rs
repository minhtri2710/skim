use super::*;
use crate::tmpdir::TmpDir;
use crate::workspace::load_workspace;
use skim_core::js::Value;

/// Frontend for workspaces without TS/JS or tree-sitter files: nothing to import or extract.
struct NoCode;

struct NoCodeProject;

impl ProjectFrontend for NoCodeProject {
    fn is_project_file(&self, _: &str) -> bool {
        false
    }
    fn ambient_files(&self) -> Vec<String> {
        Vec::new()
    }
    fn outer_files(&self) -> Vec<String> {
        Vec::new()
    }
    fn loose_files(&self) -> Vec<String> {
        Vec::new()
    }
    fn reads(&self) -> Option<&Reads> {
        None
    }
    fn imported_files(
        &mut self,
        file: &str,
        _: &str,
        _: &mut Option<String>,
    ) -> Result<Vec<String>, String> {
        panic!("no code file expected: {file}")
    }
    fn extract(
        &mut self,
        changed: &[String],
        _: &HashMap<String, Lang>,
        emit: &mut dyn FnMut(&str, FileFacts) -> Result<(), String>,
    ) -> Result<(), String> {
        for f in changed {
            emit(f, FileFacts::default())?;
        }
        Ok(())
    }
}

impl Frontends for NoCode {
    fn project<'a>(
        &'a self,
        _: &'a Workspace,
        _: &'a WorkspaceProject,
        _: &[String],
    ) -> Result<Box<dyn ProjectFrontend + 'a>, String> {
        Ok(Box::new(NoCodeProject))
    }
    fn resolve_lsp(
        &self,
        _: &Workspace,
        _: &Store,
        _: &WorkspaceProject,
        _: &LspContext,
        _: &[lsp::LspSite],
    ) -> Result<LspOutcome, String> {
        panic!("no call sites expected")
    }
}

fn set_mtime(path: &std::path::Path, secs: f64) {
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs_f64(secs);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_accessed(t).set_modified(t))
        .unwrap();
}

fn obj<'a>(v: &'a Value, k: &str) -> &'a Value {
    v.as_object().unwrap().get(k).unwrap_or(&Value::Null)
}

fn stats_js(store: &Store) -> String {
    let rows: Vec<String> = store
        .list_file_stats()
        .unwrap()
        .iter()
        .map(|s| {
            format!(
                "{{\"path\":{},\"size\":{},\"mtimeMs\":{},\"depsKey\":{},\"deps\":[{}]}}",
                js::quote(&s.path),
                js::number_to_string(s.size),
                js::number_to_string(s.mtime_ms),
                js::quote(&s.deps_key),
                s.deps
                    .iter()
                    .map(|d| js::quote(d))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        })
        .collect();
    format!("[{}]", rows.join(","))
}

/// Multi-step index runs of workspaces without code files and the reference's report, dump and stat cache after
/// each step (tests/fixtures/index-runs.json; mtimes are set explicitly so the racy rule decides like the reference).
#[test]
fn index_runs_match_reference() {
    const T0: f64 = 1_000_000_000.0;
    let cases = js::parse_json(include_str!("../../tests/fixtures/index-runs.json")).unwrap();
    let mut failures = Vec::new();
    for sc in cases.as_array().unwrap() {
        let name = obj(sc, "name").as_str().unwrap().to_string();
        let root = TmpDir::canonical(&format!("idx-{name}"));
        let write = |files: &Value, t: f64| {
            for (p, c) in files.as_object().unwrap().iter() {
                let path = root.join(&p);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, c.as_str().unwrap()).unwrap();
                set_mtime(&path, t);
            }
        };
        write(obj(sc, "files"), T0);
        let store = crate::store::open_database(":memory:").unwrap();
        let steps = obj(sc, "steps").as_array().unwrap();
        let results = obj(sc, "results").as_array().unwrap();
        for (i, (step, want)) in steps.iter().zip(results).enumerate() {
            if let Some(w) = step.as_object().unwrap().get("write") {
                write(
                    w,
                    step.as_object()
                        .unwrap()
                        .get("mtime")
                        .and_then(Value::as_f64)
                        .unwrap_or(T0 + 1.0),
                );
            }
            for r in step
                .as_object()
                .unwrap()
                .get("remove")
                .and_then(Value::as_array)
                .unwrap_or_default()
            {
                std::fs::remove_file(root.join(r.as_str().unwrap())).unwrap();
            }
            let got = load_workspace(&root.to_string_lossy())
                .and_then(|ws| index_workspace(&ws, &store, &NoCode));
            let dump = store.dump().unwrap().to_json();
            let ok = match (&got, want.as_object().unwrap().get("error")) {
                (Err(m), Some(w)) => {
                    Some(m.as_str()) == w.as_str() && dump == obj(want, "dump").to_json()
                }
                (Ok(rep), None) => {
                    rep.to_js().to_json() == obj(want, "report").to_json()
                        && dump == obj(want, "dump").to_json()
                        && stats_js(&store) == obj(want, "stats").to_json()
                }
                _ => false,
            };
            if !ok {
                failures.push(format!(
                    "{name} step {i}: got {:?}\n want report {}\n dump eq {}\n stats {}\n want stats {}",
                    got.as_ref().map(|r| r.to_js().to_json()),
                    obj(want, "report").to_json(),
                    dump == obj(want, "dump").to_json(),
                    stats_js(&store),
                    obj(want, "stats").to_json()
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A failure while writing facts rolls the whole update back.
#[test]
fn a_failure_during_the_update_keeps_the_previous_index() {
    struct Failing;
    struct FailingProject;
    impl ProjectFrontend for FailingProject {
        fn is_project_file(&self, _: &str) -> bool {
            false
        }
        fn ambient_files(&self) -> Vec<String> {
            Vec::new()
        }
        fn outer_files(&self) -> Vec<String> {
            Vec::new()
        }
        fn loose_files(&self) -> Vec<String> {
            Vec::new()
        }
        fn reads(&self) -> Option<&Reads> {
            None
        }
        fn imported_files(
            &mut self,
            _: &str,
            _: &str,
            _: &mut Option<String>,
        ) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        fn extract(
            &mut self,
            changed: &[String],
            _: &HashMap<String, Lang>,
            emit: &mut dyn FnMut(&str, FileFacts) -> Result<(), String>,
        ) -> Result<(), String> {
            emit(&changed[0], FileFacts::default())?;
            Err("disk full".into())
        }
    }
    impl Frontends for Failing {
        fn project<'a>(
            &'a self,
            _: &'a Workspace,
            _: &'a WorkspaceProject,
            _: &[String],
        ) -> Result<Box<dyn ProjectFrontend + 'a>, String> {
            Ok(Box::new(FailingProject))
        }
        fn resolve_lsp(
            &self,
            _: &Workspace,
            _: &Store,
            _: &WorkspaceProject,
            _: &LspContext,
            _: &[lsp::LspSite],
        ) -> Result<LspOutcome, String> {
            unreachable!()
        }
    }
    let root = TmpDir::new("idx-fail");
    std::fs::write(root.join("a.css"), "a{}").unwrap();
    let store = crate::store::open_database(":memory:").unwrap();
    let ws = load_workspace(&root.to_string_lossy()).unwrap();
    index_workspace(&ws, &store, &NoCode).unwrap();
    let before = store.dump().unwrap().to_json();
    std::fs::write(root.join("a.css"), "a{b:c}").unwrap();
    std::fs::write(root.join("b.css"), "b{}").unwrap();
    assert_eq!(
        index_workspace(&ws, &store, &Failing).unwrap_err(),
        "disk full"
    );
    assert_eq!(store.dump().unwrap().to_json(), before);
}

/// A commit by another connection between the plan and the write makes the plan stale: it is made again against
/// what that connection wrote, and the result equals an index made without the race.
#[test]
fn a_plan_made_before_another_commit_is_made_again() {
    use std::cell::Cell;
    struct Racing<'a> {
        db: &'a str,
        raced: Cell<bool>,
        plans: Cell<u32>,
    }
    impl Frontends for Racing<'_> {
        fn project<'a>(
            &'a self,
            ws: &'a Workspace,
            wp: &'a WorkspaceProject,
            files: &[String],
        ) -> Result<Box<dyn ProjectFrontend + 'a>, String> {
            self.plans.set(self.plans.get() + 1);
            if !self.raced.replace(true) {
                rusqlite::Connection::open(self.db)
                    .unwrap()
                    .execute_batch("INSERT INTO meta (key, value) VALUES ('other', 'writer')")
                    .unwrap();
            }
            NoCode.project(ws, wp, files)
        }
        fn resolve_lsp(
            &self,
            ws: &Workspace,
            store: &Store,
            wp: &WorkspaceProject,
            cx: &LspContext,
            sites: &[lsp::LspSite],
        ) -> Result<LspOutcome, String> {
            NoCode.resolve_lsp(ws, store, wp, cx, sites)
        }
    }
    let root = TmpDir::canonical("idx-race");
    std::fs::create_dir_all(&*root).unwrap();
    std::fs::write(root.join("a.css"), "a{}").unwrap();
    let db = root.join("skim.db").to_string_lossy().into_owned();
    let store = crate::store::open_database(&db).unwrap();
    let ws = load_workspace(&root.to_string_lossy()).unwrap();
    let fe = Racing {
        db: &db,
        raced: Cell::new(false),
        plans: Cell::new(0),
    };
    let report = index_workspace(&ws, &store, &fe).unwrap();
    assert_eq!(fe.plans.get(), 2, "the stale plan was not made again");
    assert_eq!(report.reextracted, ["a.css"]);
    let plain = crate::store::open_database(":memory:").unwrap();
    index_workspace(&ws, &plain, &NoCode).unwrap();
    for t in crate::store::TABLES {
        assert_eq!(store.count(t).unwrap(), plain.count(t).unwrap(), "{t}");
    }
}

/// A frontend holds the compiler's data of its project: it is gone before the next project is extracted and before
/// the index is written.
#[test]
fn a_frontend_is_dropped_when_its_project_is_extracted() {
    use std::cell::RefCell;
    struct Logging<'a> {
        db: &'a str,
        log: RefCell<Vec<String>>,
    }
    struct Logged<'a> {
        name: &'a str,
        by: &'a Logging<'a>,
    }
    impl ProjectFrontend for Logged<'_> {
        fn is_project_file(&self, file: &str) -> bool {
            NoCodeProject.is_project_file(file)
        }
        fn ambient_files(&self) -> Vec<String> {
            Vec::new()
        }
        fn outer_files(&self) -> Vec<String> {
            Vec::new()
        }
        fn loose_files(&self) -> Vec<String> {
            Vec::new()
        }
        fn reads(&self) -> Option<&Reads> {
            None
        }
        fn imported_files(
            &mut self,
            file: &str,
            lang: &str,
            text: &mut Option<String>,
        ) -> Result<Vec<String>, String> {
            NoCodeProject.imported_files(file, lang, text)
        }
        fn extract(
            &mut self,
            changed: &[String],
            languages: &HashMap<String, Lang>,
            emit: &mut dyn FnMut(&str, FileFacts) -> Result<(), String>,
        ) -> Result<(), String> {
            let mut log = self.by.log.borrow_mut();
            log.push(format!("extract {}", self.name));
            NoCodeProject.extract(changed, languages, emit)
        }
    }
    impl Drop for Logged<'_> {
        fn drop(&mut self) {
            let written: i64 = rusqlite::Connection::open(self.by.db)
                .unwrap()
                .query_row("SELECT count(*) FROM files", [], |r| r.get(0))
                .unwrap();
            let mut log = self.by.log.borrow_mut();
            log.push(format!("drop {}, {written} files written", self.name));
        }
    }
    impl Frontends for Logging<'_> {
        fn project<'a>(
            &'a self,
            _: &'a Workspace,
            wp: &'a WorkspaceProject,
            _: &[String],
        ) -> Result<Box<dyn ProjectFrontend + 'a>, String> {
            Ok(Box::new(Logged {
                name: &wp.name,
                by: self,
            }))
        }
        fn resolve_lsp(
            &self,
            ws: &Workspace,
            store: &Store,
            wp: &WorkspaceProject,
            cx: &LspContext,
            sites: &[lsp::LspSite],
        ) -> Result<LspOutcome, String> {
            NoCode.resolve_lsp(ws, store, wp, cx, sites)
        }
    }
    let root = TmpDir::canonical("idx-frontends");
    std::fs::write(
        root.join("skim.workspace.yaml"),
        "projects: [{name: one, path: one}, {name: two, path: two}]\n",
    )
    .unwrap();
    for p in ["one", "two"] {
        std::fs::create_dir(root.join(p)).unwrap();
        std::fs::write(root.join(p).join("a.css"), "a{}").unwrap();
    }
    let db = root.join("skim.db").to_string_lossy().into_owned();
    let store = crate::store::open_database(&db).unwrap();
    let ws = load_workspace(root.str()).unwrap();
    let fe = Logging {
        db: &db,
        log: RefCell::default(),
    };
    let report = index_workspace(&ws, &store, &fe).unwrap();
    assert_eq!(report.reextracted, ["one/a.css", "two/a.css"]);
    assert_eq!(
        *fe.log.borrow(),
        [
            "extract one",
            "drop one, 0 files written",
            "extract two",
            "drop two, 0 files written"
        ]
    );
}

/// Changing the LSP server command for one language (go) invalidates only that language's files, leaving other
/// languages (python, typescript) untouched.
#[test]
fn changing_one_language_lsp_server_only_invalidates_that_language() {
    let root = TmpDir::canonical("idx-lsp-per-lang-salt");
    std::fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true},"include":["a.ts"]}"#,
    )
    .unwrap();
    std::fs::write(root.join("a.ts"), "export const x = 1;\n").unwrap();
    std::fs::write(root.join("b.py"), "def f():\n    return 1\n").unwrap();
    std::fs::write(
        root.join("c.go"),
        "package main\nfunc g() int { return 1 }\n",
    )
    .unwrap();
    std::fs::write(
        root.join(".skim-rules.yaml"),
        concat!(
            "lsp:\n",
            "  enabled: true\n",
            "  servers:\n",
            "    go: { command: [\"skim-missing-gopls-v1\"] }\n",
            "    python: { command: [\"skim-missing-pyright-v1\"] }\n",
        ),
    )
    .unwrap();

    let store = crate::store::open_database(":memory:").unwrap();
    let ws1 = load_workspace(&root.to_string_lossy()).unwrap();
    let first = index_workspace(&ws1, &store, &crate::index::frontend::Native).unwrap();
    assert_eq!(first.reextracted, ["a.ts", "b.py", "c.go"]);

    // Change only the Go server config; Python and TypeScript files must stay fresh.
    std::fs::write(
        root.join(".skim-rules.yaml"),
        concat!(
            "lsp:\n",
            "  enabled: true\n",
            "  servers:\n",
            "    go: { command: [\"skim-missing-gopls-v2\"] }\n",
            "    python: { command: [\"skim-missing-pyright-v1\"] }\n",
        ),
    )
    .unwrap();
    let ws2 = load_workspace(&root.to_string_lossy()).unwrap();
    let second = index_workspace(&ws2, &store, &crate::index::frontend::Native).unwrap();
    assert_eq!(
        second.reextracted,
        ["c.go"],
        "only Go files should be re-extracted when Go's LSP server changes"
    );
}

/// A revision index whose build starts while a run that learns a secret has not committed: it may have asked the live
/// index before, so it is noted and looked at again.
#[test]
fn a_revision_begun_before_the_commit_is_looked_at_again() {
    struct Building(std::path::PathBuf);
    impl Frontends for Building {
        fn project<'a>(
            &'a self,
            ws: &'a Workspace,
            wp: &'a WorkspaceProject,
            files: &[String],
        ) -> Result<Box<dyn ProjectFrontend + 'a>, String> {
            std::fs::write(&self.0, "").unwrap();
            NoCode.project(ws, wp, files)
        }
        fn resolve_lsp(
            &self,
            ws: &Workspace,
            store: &Store,
            wp: &WorkspaceProject,
            cx: &LspContext,
            sites: &[lsp::LspSite],
        ) -> Result<LspOutcome, String> {
            NoCode.resolve_lsp(ws, store, wp, cx, sites)
        }
    }
    let root = TmpDir::canonical("idx-building");
    let dir = root.join(".skim");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(root.join("a.css"), "a{}").unwrap();
    let store = crate::store::open_database(&dir.join("skim.db").to_string_lossy()).unwrap();
    let ws = || load_workspace(&root.to_string_lossy()).unwrap();
    index_workspace(&ws(), &store, &NoCode).unwrap();
    std::fs::write(root.join(".env"), "API_TOKEN=Tb6Yq1Rm8Wd3Kz5Hs9Lf\n").unwrap();
    let finished = dir.join(format!("base-{}.db", "a".repeat(40)));
    let partial = dir.join(format!(
        "base-{}.db.{}-0.partial",
        "a".repeat(40),
        std::process::id()
    ));
    index_workspace(&ws(), &store, &Building(partial.clone())).unwrap();
    assert!(partial.exists(), "a running build is left");
    assert_ne!(
        store.meta("revisions").unwrap(),
        store.meta("secret_changes").unwrap()
    );
    std::fs::rename(&partial, &finished).unwrap();
    index_workspace(&ws(), &store, &NoCode).unwrap();
    assert!(!finished.exists());
    assert_eq!(
        store.meta("revisions").unwrap(),
        store.meta("secret_changes").unwrap()
    );
}
