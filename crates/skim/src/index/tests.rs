use super::*;
use crate::js::Value;
use crate::workspace::load_workspace;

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
        let root = std::env::temp_dir().join(format!("skim-idx-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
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
        std::fs::remove_dir_all(&root).unwrap();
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
    let root = std::env::temp_dir().join(format!("skim-idx-fail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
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
    std::fs::remove_dir_all(&root).unwrap();
}
