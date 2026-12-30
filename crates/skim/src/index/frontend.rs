//! The native extraction backends of an index run (the extract half of src/index/indexer.ts): the TypeScript
//! programs of a project for TS/JS files, the tree-sitter project for syntax languages, and the SQL reader.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use super::{FileFacts, Frontends, LspContext, LspOutcome, ProjectFrontend};
use crate::extract::calls::CallExtractor;
use crate::extract::effects::extract_effects;
use crate::extract::entrypoints::extract_entry_points;
use crate::extract::modules::ModuleResolver;
use crate::extract::program::Project;
use crate::extract::refs::RefExtractor;
use crate::extract::symbols::{Checkers, SymbolTable, interface_hash};
use crate::lang::catalog::{Catalog, compile_catalog};
use crate::lang::sql::sql_file_facts;
use crate::lang::syntax::SyntaxProject;
use crate::lang::{self, Lang};
use crate::manifests::ManifestIndex;
use crate::reads::Reads;
use crate::store::Store;
use crate::workspace::{Workspace, WorkspaceProject};
use crate::{fsx, lsp, npath};
use skim_core::model::sha256;
use skim_core::sort::sort_by;

pub struct Native;

#[cfg(test)]
thread_local! {
    /// How many syntax projects this thread has built.
    static SYNTAX_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct NativeProject<'a> {
    ws: &'a Workspace,
    wp: &'a WorkspaceProject,
    project: Project,
    manifests: ManifestIndex<'a>,
    catalog: Rc<Catalog>,
    all: Vec<String>,
    /// Built once a syntax file needs import resolution or extraction.
    syntax: Option<SyntaxProject>,
}

impl NativeProject<'_> {
    fn syntax(&mut self) -> &SyntaxProject {
        if self.syntax.is_none() {
            #[cfg(test)]
            SYNTAX_BUILDS.set(SYNTAX_BUILDS.get() + 1);
            let (root, prefix) = (PathBuf::from(&self.wp.root), self.wp.prefix.clone());
            let abs = Box::new(move |f: &str| root.join(&f[prefix.len()..]));
            self.syntax = Some(
                SyntaxProject::new(&self.wp.prefix, &self.all, abs, Rc::clone(&self.catalog))
                    .noting(Arc::clone(&self.project.reads))
                    .with_compile_db(crate::lang::compile_db::load_noting(
                        &self.wp.root,
                        &self.wp.prefix,
                        Some(&self.project.reads),
                    )),
            );
        }
        self.syntax.as_ref().unwrap()
    }

    fn read(&self, file: &str) -> Result<String, String> {
        fsx::read_utf8(Path::new(&self.project.abs_path(file)?))
    }
}

impl ProjectFrontend for NativeProject<'_> {
    fn is_project_file(&self, file: &str) -> bool {
        self.project.is_project_file(file)
    }

    fn ambient_files(&self) -> Vec<String> {
        self.project.ambient_files.clone()
    }

    fn outer_files(&self) -> Vec<String> {
        self.project.outer_files.clone()
    }

    fn loose_files(&self) -> Vec<String> {
        self.project.loose_files.clone()
    }

    fn reads(&self) -> Option<&Reads> {
        Some(&self.project.reads)
    }

    fn imported_files(
        &mut self,
        file: &str,
        lang: &str,
        text: &mut Option<String>,
    ) -> Result<Vec<String>, String> {
        if matches!(lang, "typescript" | "javascript") {
            if text.is_none() {
                *text = Some(self.read(file)?);
            }
            let resolver = ModuleResolver::new(
                &self.project,
                &self.manifests,
                &self.ws.config.strings("exoticRequireStrings"),
            );
            return resolver.imported_files(file, text.as_deref().unwrap());
        }
        Ok(self.syntax().imported_files(file))
    }

    fn extract(
        &mut self,
        changed: &[String],
        languages: &HashMap<String, Lang>,
        emit: &mut dyn FnMut(&str, FileFacts) -> Result<(), String>,
    ) -> Result<(), String> {
        if changed
            .iter()
            .any(|f| lang::is_syntax_language(Some(languages[f])))
        {
            self.syntax();
        }
        let project = &self.project;
        let cx = Checkers::new(project);
        let symbols = SymbolTable::new(project);
        let calls = CallExtractor::new(project, &symbols, &cx);
        let refs = RefExtractor::new(project, &symbols, &cx);
        let resolver = ModuleResolver::new(
            project,
            &self.manifests,
            &self.ws.config.strings("exoticRequireStrings"),
        );
        // TS/JS files one program at a time, each program released after its last file (facts go by file, so the
        // order does not change them); a declaration in a released program's file loads that program again
        let program = |f: &String| {
            if lang::is_typescript_family(Some(languages[f])) {
                project.program_index(f).map_or(-1.0, |i| i as f64)
            } else {
                -1.0
            }
        };
        let order = sort_by(changed.to_vec(), |f| skim_core::keys![program(f), f]);
        let is_syntax = |f: &String| lang::is_syntax_language(Some(languages[f]));
        // when this round has every syntax file, no later round needs the parsed ones: they are dropped after the
        // last, so they are not held together with the TypeScript programs
        let last_syntax = (languages.keys().filter(|f| is_syntax(f)).count()
            == order.iter().filter(|f| is_syntax(f)).count())
        .then(|| order.iter().rposition(is_syntax))
        .flatten();
        for (i, file) in order.iter().enumerate() {
            let l = languages[file];
            if lang::is_syntax_language(Some(l)) {
                let syntax = self.syntax.as_ref().unwrap();
                let f = syntax.facts(file);
                emit(
                    file,
                    FileFacts {
                        symbols: f.symbols,
                        edges: f.edges,
                        refs: f.refs,
                        effects: f.effects,
                        entry_points: f.entry_points,
                        lsp_sites: f.lsp_sites,
                        source_hash: Some(syntax.source_hash(file)),
                        interface_hash: Some(syntax.interface_hash(file)),
                    },
                )?;
                if Some(i) == last_syntax {
                    self.syntax = None;
                }
                continue;
            }
            if l == "sql" {
                let text = self.read(file)?;
                let f = sql_file_facts(file, &text);
                emit(
                    file,
                    FileFacts {
                        symbols: f.symbols,
                        effects: f.effects,
                        source_hash: Some(sha256(&text)),
                        ..FileFacts::default()
                    },
                )?;
                continue;
            }
            if !lang::is_typescript_family(Some(l)) {
                emit(file, FileFacts::default())?;
                continue;
            }
            let file_calls = calls.for_file(file)?;
            let entry = extract_entry_points(
                project,
                file,
                &file_calls,
                &calls,
                &symbols,
                &cx,
                &self.catalog,
            )?;
            let mut edges = resolver.edges(file, &cx)?;
            edges.extend(file_calls.edges.iter().cloned());
            edges.extend(entry.edges);
            let effects = extract_effects(project, file, &file_calls, &calls, &cx, &self.catalog)?;
            let own_symbols = symbols.for_file(file, &cx)?.symbols.clone();
            let facts = FileFacts {
                symbols: own_symbols.clone(),
                edges,
                refs: refs.for_file(file)?,
                effects,
                entry_points: entry.entry_points,
                lsp_sites: Vec::new(),
                source_hash: Some(
                    project
                        .source_hash(file)?
                        .ok_or_else(|| format!("the program of {file} did not read it"))?,
                ),
                // JSDoc types are comments, which the token fingerprint skips: a JavaScript file shows all of it
                interface_hash: (l == "typescript").then(|| {
                    interface_hash(
                        project.source_file(file).expect("indexed file"),
                        &own_symbols,
                    )
                }),
            };
            emit(file, facts)?;
            if order
                .get(i + 1)
                .is_none_or(|next| program(next) != program(file))
            {
                cx.release(file);
                project.release_program(file);
            }
        }
        Ok(())
    }
}

impl Frontends for Native {
    fn project<'a>(
        &'a self,
        ws: &'a Workspace,
        wp: &'a WorkspaceProject,
        discovered: &[String],
    ) -> Result<Box<dyn ProjectFrontend + 'a>, String> {
        let project = Project::load(wp, discovered)?;
        Ok(Box::new(NativeProject {
            ws,
            wp,
            manifests: ManifestIndex::new(ws).noting(Arc::clone(&project.reads)),
            project,
            catalog: Rc::new(compile_catalog(&ws.config)),
            all: discovered
                .iter()
                .map(|f| format!("{}{f}", wp.prefix))
                .collect(),
            syntax: None,
        }))
    }

    fn resolve_lsp(
        &self,
        ws: &Workspace,
        store: &Store,
        wp: &WorkspaceProject,
        ctx: &LspContext,
        sites: &[lsp::LspSite],
    ) -> Result<LspOutcome, String> {
        let abs_path = |f: &str| {
            f.strip_prefix(wp.prefix.as_str())
                .map(|rest| npath::join(&[&wp.root, rest]))
                .ok_or_else(|| format!("not a file of this project: {f}"))
        };
        let from_absolute = |p: &str| ws.from_absolute(p);
        let symbols = |f: &str| match ctx.facts.get(f) {
            Some(ff) => Ok(ff.symbols.clone()),
            None => store.list_symbols(Some(f)).map_err(|e| e.to_string()),
        };
        let content_hash = |f: &str| ctx.content_hashes.get(f).cloned();
        let language = |f: &str| ctx.languages.get(f).copied();
        let project = lsp::LspProject {
            root: &wp.root,
            abs_path: &abs_path,
            from_absolute: &from_absolute,
            symbols: &symbols,
            content_hash: &content_hash,
            language: &language,
        };
        let r = lsp::resolve_with_lsp(ws.config.get("lsp"), &ws.root, &project, sites)?;
        Ok(LspOutcome {
            edges: r.edges,
            superseded: r.superseded,
            caveats: r.caveats,
            requests: r.requests,
            changed: r.changed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::index_workspace;
    use crate::tmpdir::TmpDir;
    use crate::workspace::load_workspace;
    use skim_core::js::{self, Value};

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

    fn report_js(v: &Value) -> Value {
        let mut o = v.as_object().unwrap().clone();
        o = o
            .iter()
            .filter(|(k, _)| k != "read")
            .map(|(k, v)| (k, v.clone()))
            .collect();
        Value::Object(o)
    }

    /// Index of every repository fixture and benchmark corpus directory against the reference
    /// (tests/fixtures/index-ref.json from $S/yp/idxdump.ts): the report and every store table. Symbol signatures
    /// may differ only by approved printer deltas, counted exactly.
    #[test]
    fn index_matches_reference() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let fixture = js::parse_json(include_str!("../../tests/fixtures/index-ref.json")).unwrap();
        let mut failures = Vec::new();
        let mut deltas = std::collections::BTreeMap::new();
        for (dir, want) in fixture.as_object().unwrap().iter() {
            let _guard = TmpDir::new(&format!("idx-ref-{}", dir.replace('/', "-")));
            let tmp = _guard.to_path_buf();
            copy_dir(&repo.join(&dir), &tmp);
            let root = std::fs::canonicalize(&tmp)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let store = crate::store::open_database(":memory:").unwrap();
            let got = load_workspace(&root).and_then(|ws| index_workspace(&ws, &store, &Native));
            let got = match got {
                Ok(r) => format!(
                    "{{\"report\":{},\"dump\":{}}}",
                    report_js(&r.to_js()).to_json(),
                    store.dump().unwrap().to_json()
                ),
                Err(e) => format!("{{\"error\":{}}}", js::quote(&e)),
            };
            let got = js::parse_json(&got.replace(&root, "<ROOT>")).unwrap();
            let (g, w) = (got.as_object().unwrap(), want.as_object().unwrap());
            assert_eq!(g.keys(), w.keys(), "{dir}: {:?}", g.get("error"));
            let mut out = Vec::new();
            if g.get("report") != w.get("report") {
                out.push(format!(
                    "{dir} report: want {} got {}",
                    w.get("report").map_or_else(String::new, Value::to_json),
                    g.get("report").map_or_else(String::new, Value::to_json)
                ));
            }
            if let (Some(gd), Some(wd)) = (
                g.get("dump").and_then(Value::as_object),
                w.get("dump").and_then(Value::as_object),
            ) {
                assert_eq!(gd.keys(), wd.keys());
                for table in wd.keys() {
                    let (gt, wt) = (
                        gd.get(&table).unwrap().as_array().unwrap(),
                        wd.get(&table).unwrap().as_array().unwrap(),
                    );
                    let label = format!("{dir} {table}");
                    if table == "symbols" {
                        crate::extract::testkit::diff_symbols(
                            &label,
                            gt,
                            wt,
                            &mut deltas,
                            &mut out,
                        );
                    } else {
                        crate::extract::testkit::diff_lists(&label, gt, wt, &mut out);
                    }
                }
            }
            failures.extend(out);
            // a warm run over the unchanged tree re-extracts and rewrites nothing
            if g.contains_key("dump") {
                let before = store.dump().unwrap().to_json();
                let again = load_workspace(&root)
                    .and_then(|ws| index_workspace(&ws, &store, &Native))
                    .unwrap();
                assert!(
                    again.reextracted.is_empty() && again.removed.is_empty(),
                    "{dir}: warm run re-extracted {:?}",
                    again.reextracted
                );
                assert_eq!(
                    store.dump().unwrap().to_json(),
                    before,
                    "{dir}: warm run changed the store"
                );
            }
            let _ = std::fs::remove_dir_all(&tmp);
        }
        assert!(
            failures.is_empty(),
            "{} differences:\n{}",
            failures.len(),
            failures.join("\n")
        );
        assert_eq!(
            deltas,
            [("package-path", 4), ("union-order", 1)]
                .into_iter()
                .collect(),
            "printer deltas"
        );
    }

    /// The parsed syntax files are gone when the TypeScript files are extracted, unless a later round may need them.
    #[test]
    fn syntax_files_are_dropped_before_the_typescript_programs() {
        let tmp = TmpDir::canonical("idx-syntax-drop");
        for (file, text) in [
            ("tsconfig.json", r#"{"compilerOptions":{"types":[]}}"#),
            ("a.py", "def a():\n    return 1\n"),
            ("b.py", "def b():\n    return 2\n"),
            ("c.ts", "export const c = 1;\n"),
        ] {
            std::fs::write(tmp.join(file), text).unwrap();
        }
        let ws = load_workspace(tmp.str()).unwrap();
        let wp = &ws.projects[0];
        let files = ["a.py", "b.py", "c.ts"].map(String::from);
        let languages: HashMap<String, Lang> = files
            .iter()
            .map(|f| (f.clone(), lang::language_of(f).unwrap()))
            .collect();
        // whether the syntax project, which shares the catalog, is alive when each file's facts are given
        let alive = |round: &[String]| {
            let catalog = Rc::new(compile_catalog(&ws.config));
            let mut project = NativeProject {
                ws: &ws,
                wp,
                project: Project::load(wp, &files).unwrap(),
                manifests: ManifestIndex::new(&ws),
                catalog: Rc::clone(&catalog),
                all: files.to_vec(),
                syntax: None,
            };
            let mut seen = Vec::new();
            project
                .extract(round, &languages, &mut |file, _| {
                    seen.push((file.to_string(), Rc::strong_count(&catalog) > 2));
                    Ok(())
                })
                .unwrap();
            seen
        };
        let of = |seen: &[(&str, bool)]| -> Vec<(String, bool)> {
            seen.iter().map(|(f, a)| (f.to_string(), *a)).collect()
        };
        assert_eq!(
            alive(&files),
            of(&[("a.py", true), ("b.py", true), ("c.ts", false)])
        );
        assert_eq!(
            alive(&[files[0].clone(), files[2].clone()]),
            of(&[("a.py", true), ("c.ts", true)])
        );
    }

    /// Dropping the syntax project early never makes a run parse twice: one is built by a full index and one by a run
    /// that extracts in two rounds, the second for the importer of a changed file.
    #[test]
    fn an_index_run_builds_one_syntax_project() {
        let tmp = TmpDir::canonical("idx-syntax-builds");
        let write = |file: &str, text: &str| std::fs::write(tmp.join(file), text).unwrap();
        write("tsconfig.json", r#"{"compilerOptions":{"types":[]}}"#);
        write("a.py", "def a():\n    return 1\n");
        write("b.py", "from a import a\n\ndef b():\n    return a()\n");
        write("c.ts", "export const c = 1;\n");
        let store = crate::store::open_database(":memory:").unwrap();
        let run = || {
            SYNTAX_BUILDS.set(0);
            let ws = load_workspace(tmp.str()).unwrap();
            let report = index_workspace(&ws, &store, &Native).unwrap();
            (report.reextracted, SYNTAX_BUILDS.get())
        };
        let all = ["a.py", "b.py", "c.ts"].map(String::from).to_vec();
        assert_eq!(run(), (all.clone(), 1));
        write("a.py", "def a(x=1):\n    return x\n");
        write("c.ts", "export const c = 2;\n");
        assert_eq!(run(), (all, 1));
    }

    /// The opt-in LSP pass against the reference (tests/fixtures/lsp-index.json from $S/yp/lspref.ts, the scenario of
    /// test/lsp.test.ts): with a server that answers, the untyped call becomes an lsp edge and a fresh store with the
    /// same cache sends no requests; with a server that hangs, it is killed after timeoutMs and scope edges stay.
    #[test]
    fn lsp_index_matches_reference() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let fixture = js::parse_json(include_str!("../../tests/fixtures/lsp-index.json")).unwrap();
        let exe = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        for variant in ["ok", "hang"] {
            let tmp = TmpDir::new(&format!("lsp-idx-{variant}"));
            copy_dir(&repo.join("test/fixtures/typed/py"), &tmp.join("py"));
            let root = std::fs::canonicalize(&tmp)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let log = format!("{root}/requests.log");
            let config = format!("{root}/fake.json");
            std::fs::write(&config, format!("{{\"root\":{},\"log\":{},\"hang\":{},\"answers\":{{\"service.py:23:6\":[{{\"file\":\"py/svc/notify.py\",\"line\":11,\"character\":8}}]}}}}", js::quote(&root), js::quote(&log), variant == "hang")).unwrap();
            let command = format!(
                "[{},\"--exact\",\"lsp::tests::fake_server\",\"--nocapture\",{}]",
                js::quote(&exe),
                js::quote(&config)
            );
            let timeout = if variant == "hang" { 300 } else { 5000 };
            std::fs::write(tmp.join(".skim-rules.yaml"), format!("exclude: ['requests\\.log$', 'fake\\.json$']\nlsp:\n  enabled: true\n  timeoutMs: {timeout}\n  servers:\n    python: {{ command: {command} }}")).unwrap();
            let requests = || -> Vec<String> {
                std::fs::read_to_string(&log)
                    .unwrap_or_default()
                    .lines()
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect()
            };
            let mask = |s: String| {
                let v = js::parse_json(&s.replace(&root, "<ROOT>").replace(&exe, "<EXE>")).unwrap();
                // merkle hashes and cache keys fold in the server identity (this binary, not the reference's runtime)
                let mut o = v.as_object().unwrap().clone();
                if let Some(Value::Object(d)) = o.get("dump") {
                    let mut d = d.clone();
                    let files: Vec<Value> = d
                        .get("files")
                        .unwrap()
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|f| {
                            let mut f = f.as_object().unwrap().clone();
                            f.insert("merkle_hash".into(), Value::Null);
                            Value::Object(f)
                        })
                        .collect();
                    d.insert("files".into(), Value::Array(files));
                    o.insert("dump".into(), Value::Object(d));
                }
                if let Some(Value::Object(c)) = o.get("cache") {
                    let files = c
                        .get("files")
                        .unwrap()
                        .as_object()
                        .unwrap()
                        .iter()
                        .map(|(k, e)| {
                            let mut e = e.as_object().unwrap().clone();
                            e.insert("key".into(), Value::Null);
                            (k, Value::Object(e))
                        })
                        .collect();
                    o.insert(
                        "cache".into(),
                        Value::Object(
                            [("files".to_string(), Value::Object(files))]
                                .into_iter()
                                .collect(),
                        ),
                    );
                }
                Value::Object(o).to_json()
            };
            let want = fixture
                .as_object()
                .unwrap()
                .get(variant)
                .unwrap()
                .as_object()
                .unwrap();
            let store = crate::store::open_database(":memory:").unwrap();
            let started = std::time::Instant::now();
            let report = index_workspace(&load_workspace(&root).unwrap(), &store, &Native).unwrap();
            assert!(
                started.elapsed().as_millis() < 5000,
                "{variant}: took {:?}",
                started.elapsed()
            );
            let pids: Vec<i32> = requests()
                .iter()
                .filter_map(|l| l.strip_prefix("pid ").map(|p| p.parse().unwrap()))
                .collect();
            assert_eq!(pids.len(), 1, "{variant}: one server per run");
            // SAFETY: kill with signal 0 only checks that the process exists.
            assert_ne!(
                unsafe { libc::kill(pids[0], 0) },
                0,
                "{variant}: the server process is gone"
            );
            let methods = |r: Vec<String>| {
                format!(
                    "[{}]",
                    r.iter()
                        .filter(|l| !l.starts_with("pid "))
                        .map(|l| js::quote(l))
                        .collect::<Vec<_>>()
                        .join(",")
                )
            };
            let cache = std::fs::read_to_string(tmp.join(".skim/lsp-cache.json")).unwrap();
            let cold = format!(
                "{{\"report\":{},\"dump\":{},\"requests\":{},\"cache\":{cache}}}",
                report_js(&report.to_js()).to_json(),
                store.dump().unwrap().to_json(),
                methods(requests())
            );
            assert_eq!(
                mask(cold),
                mask(want.get("cold").unwrap().to_json()),
                "{variant}: cold"
            );
            let warm_store = crate::store::open_database(":memory:").unwrap();
            let again =
                index_workspace(&load_workspace(&root).unwrap(), &warm_store, &Native).unwrap();
            let warm = format!(
                "{{\"report\":{},\"dump\":{},\"requests\":{}}}",
                report_js(&again.to_js()).to_json(),
                warm_store.dump().unwrap().to_json(),
                methods(requests())
            );
            assert_eq!(
                mask(warm),
                mask(want.get("warm").unwrap().to_json()),
                "{variant}: warm"
            );
            if variant == "ok" {
                // an unchanged tree re-extracts nothing and asks nothing
                let before = requests().len();
                assert_eq!(
                    index_workspace(&load_workspace(&root).unwrap(), &store, &Native)
                        .unwrap()
                        .lsp_requests,
                    0
                );
                assert_eq!(requests().len(), before);
            }
        }
    }

    /// test/lsp.test.ts: a missing server binary is a caveat and the index keeps the scope edges; references at
    /// query time come from the server through the same client.
    #[test]
    fn lsp_missing_server_and_references() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tmp = TmpDir::new("lsp-miss");
        copy_dir(&repo.join("test/fixtures/typed/py"), &tmp.join("py"));
        let root = std::fs::canonicalize(&tmp)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        std::fs::write(tmp.join(".skim-rules.yaml"), "lsp:\n  enabled: true\n  servers:\n    python: { command: [\"skim-no-such-language-server\"] }\n").unwrap();
        let store = crate::store::open_database(":memory:").unwrap();
        let ws = load_workspace(&root).unwrap();
        let report = index_workspace(&ws, &store, &Native).unwrap();
        assert_eq!(
            report.caveats,
            [
                "lsp: python server 'skim-no-such-language-server' is not on PATH; python calls use scope resolution only"
            ]
        );
        let edges: Vec<(String, String)> = store
            .edges_from("py/svc/service.py#untyped", None)
            .unwrap()
            .into_iter()
            .map(|e| (e.to_id, e.provenance.source))
            .collect();
        assert_eq!(
            edges,
            [("unresolved:close".to_string(), "scope".to_string())]
        );
        let missing = crate::lsp::lsp_references(
            ws.config.get("lsp"),
            "python",
            &root,
            &format!("{root}/py/svc/notify.py"),
            &|p| ws.from_absolute(p),
            11,
            8,
        )
        .unwrap();
        assert_eq!(
            missing.caveats,
            [
                "lsp: python server 'skim-no-such-language-server' is not on PATH; references come from the index only"
            ]
        );

        let exe = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let config = format!("{root}/fake.json");
        std::fs::write(&config, format!("{{\"root\":{},\"log\":{},\"answers\":{{}},\"references\":{{\"notify.py:11:8\":[{{\"file\":\"py/svc/service.py\",\"line\":10,\"character\":14}},{{\"file\":\"py/svc/service.py\",\"line\":23,\"character\":6}}]}}}}", js::quote(&root), js::quote(&format!("{root}/requests.log")))).unwrap();
        let lsp = js::parse_json(&format!("{{\"enabled\":true,\"servers\":{{\"python\":{{\"command\":[{},\"--exact\",\"lsp::tests::fake_server\",\"--nocapture\",{}]}}}},\"timeoutMs\":5000,\"concurrency\":4}}", js::quote(&exe), js::quote(&config))).unwrap();
        let r = crate::lsp::lsp_references(
            &lsp,
            "python",
            &root,
            &format!("{root}/py/svc/notify.py"),
            &|p| ws.from_absolute(p),
            11,
            8,
        )
        .unwrap();
        assert!(r.caveats.is_empty(), "{:?}", r.caveats);
        let got: Vec<(String, String, String)> = r
            .locations
            .iter()
            .map(|(f, l, c)| (f.clone(), l.to_json(), c.to_json()))
            .collect();
        let want: Vec<(String, String, String)> = [
            ("py/svc/service.py", "10", "14"),
            ("py/svc/service.py", "23", "6"),
        ]
        .iter()
        .map(|(f, l, c)| (f.to_string(), l.to_string(), c.to_string()))
        .collect();
        assert_eq!(got, want);
        assert!(
            std::fs::read_to_string(format!("{root}/requests.log"))
                .unwrap()
                .lines()
                .any(|l| l == "textDocument/references")
        );
        // a language without a server configuration asks nothing
        assert!(
            crate::lsp::lsp_references(&lsp, "lua", &root, "x", &|_| None, 0, 0)
                .unwrap()
                .locations
                .is_empty()
        );
    }

    #[test]
    fn only_registered_extensions_and_explicit_methods_are_indexed() {
        let tmp = TmpDir::new("idx-catalog");
        std::fs::write(
            tmp.join("tsconfig.json"),
            r#"{"compilerOptions":{"types":[]}}"#,
        )
        .unwrap();
        for name in ["x.constructor", "y.toString", "z.__proto__"] {
            std::fs::write(tmp.join(name), "ignored").unwrap();
        }
        std::fs::write(
            tmp.join("client.ts"),
            r#"import { client } from "redis";
export function run() {
    client.constructor("audit");
    client.toString("not an effect");
    client.SET("user", 1);
}"#,
        )
        .unwrap();
        std::fs::write(
            tmp.join("redis.d.ts"),
            r#"declare module "redis" {
    export const client: {
        constructor(key: string): void;
        toString(key: string): string;
        SET(key: string, v: number): void;
    };
}"#,
        )
        .unwrap();
        std::fs::write(
            tmp.join(".skim-rules.yaml"),
            "effects:
  - language: typescript
    module: ^redis$
    member: ^constructor$
    kind: db-read
    operation: audit
",
        )
        .unwrap();
        let store = crate::store::open_database(":memory:").unwrap();
        let ws = load_workspace(tmp.str()).unwrap();
        let report = index_workspace(&ws, &store, &Native).unwrap();
        assert_eq!(report.scanned, 1);
        assert_eq!(report.reextracted, ["client.ts"]);
        let effects = store.list_effects().unwrap();
        assert_eq!(
            effects
                .iter()
                .map(|e| (e.kind.as_str(), e.operation.as_str(), e.target.as_str()))
                .collect::<Vec<_>>(),
            [("db-read", "audit", "audit"), ("db-write", "set", "user")]
        );
    }

    /// Scenarios of tests/fixtures/index-scenarios.json (from $S/yp/idxscen.ts) indexed natively; the differences from
    /// the reference.
    fn scenario_differences(selected: &dyn Fn(&str) -> bool) -> Vec<String> {
        let fixture =
            js::parse_json(include_str!("../../tests/fixtures/index-scenarios.json")).unwrap();
        let mut failures = Vec::new();
        for sc in fixture.as_array().unwrap() {
            let sc = sc.as_object().unwrap();
            let name = sc.get("name").unwrap().as_str().unwrap();
            if !selected(name) {
                continue;
            }
            let tmp = TmpDir::new(&format!("idx-scen-{name}"));
            let root = std::fs::canonicalize(&tmp)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            for (p, c) in sc.get("files").unwrap().as_object().unwrap().iter() {
                let path = Path::new(&root).join(&p);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, c.as_str().unwrap()).unwrap();
            }
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&root)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            let store = crate::store::open_database(":memory:").unwrap();
            let rel = npath::relative(&npath::cwd(), &root);
            let run = || {
                let got = match load_workspace(&root)
                    .and_then(|ws| index_workspace(&ws, &store, &Native))
                {
                    Ok(r) => format!(
                        "{{\"report\":{},\"dump\":{}}}",
                        report_js(&r.to_js()).to_json(),
                        store.dump().unwrap().to_json()
                    ),
                    Err(e) => format!("{{\"error\":{}}}", js::quote(&e)),
                };
                js::parse_json(&got.replace(&rel, "<RELROOT>").replace(&root, "<ROOT>")).unwrap()
            };
            let mut deltas = std::collections::BTreeMap::new();
            let mut check = |phase: &str, got: Value, want: &Value| {
                let (g, w) = (got.as_object().unwrap(), want.as_object().unwrap());
                if g.get("error") != w.get("error") {
                    failures.push(format!(
                        "{name} {phase}: want {} got {}",
                        want.to_json().chars().take(600).collect::<String>(),
                        got.to_json().chars().take(600).collect::<String>()
                    ));
                    return;
                }
                if g.get("report") != w.get("report") {
                    failures.push(format!(
                        "{name} {phase} report: want {} got {}",
                        w.get("report").unwrap().to_json(),
                        g.get("report").unwrap().to_json()
                    ));
                }
                if let (Some(gd), Some(wd)) = (
                    g.get("dump").and_then(Value::as_object),
                    w.get("dump").and_then(Value::as_object),
                ) {
                    for table in wd.keys() {
                        let (gt, wt) = (
                            gd.get(&table).unwrap().as_array().unwrap(),
                            wd.get(&table).unwrap().as_array().unwrap(),
                        );
                        let label = format!("{name} {phase} {table}");
                        if table == "symbols" {
                            crate::extract::testkit::diff_symbols(
                                &label,
                                gt,
                                wt,
                                &mut deltas,
                                &mut failures,
                            );
                        } else {
                            crate::extract::testkit::diff_lists(&label, gt, wt, &mut failures);
                        }
                    }
                }
            };
            check("cold", run(), sc.get("cold").unwrap());
            if let Some(edit) = sc.get("edit").and_then(Value::as_object) {
                for (p, c) in edit.iter() {
                    let path = Path::new(&root).join(&p);
                    match c.as_str() {
                        Some(text) => std::fs::write(&path, text).unwrap(),
                        None => std::fs::remove_file(&path).unwrap(),
                    }
                }
                check("warm", run(), sc.get("warm").unwrap());
            }
            assert!(deltas.is_empty(), "{name}: printer deltas {deltas:?}");
        }
        failures
    }

    /// TypeScript CommonJS JS modules (require, module.exports, exports.x, JSDoc types through a required module).
    const COMMONJS: &[&str] = &[
        "node10-js-require",
        "bundler-js-require",
        "classic-js-require",
        "cjs-forms",
    ];

    /// Malformed sources of every language index without failing and an edit then re-extracts; a malformed tsconfig
    /// fails the index with the compiler's diagnostic; unlisted methods contribute no effects.
    #[test]
    fn index_scenarios_match_reference() {
        let failures = scenario_differences(&|n| !COMMONJS.contains(&n));
        assert!(
            failures.is_empty(),
            "{} differences:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    /// The approved intentional TS7 delta class "commonjs-js": tsrs types CommonJS JS modules with TypeScript 7
    /// semantics (module.exports = {...} is a plain object type, not a namespace; exports.x marks the declaration
    /// exported; JSDoc types through a required module lose typed call edges and refs). Its differences from the
    /// reference are counted exactly per scenario and table, so any other or new difference fails.
    /// The approved TS7 JS-only delta "js-constructor" is not counted here: TypeScript 5 types `this` in an ES5
    /// constructor function (isJSConstructor) and tsrs does not (its node builder has the branch commented out), so
    /// `var that = this; that.go()` stays unresolved and `that` prints as any. It shows in the bundled bootstrap and
    /// jquery of java-owasp-benchmark (edges and signatures only, refs equal); no fixture here has such a file.
    #[test]
    fn commonjs_scenarios_match_reference() {
        let mut counts: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        for f in scenario_differences(&|n| COMMONJS.contains(&n)) {
            let mut words = f.split_whitespace();
            let (name, phase, table) = (
                words.next().unwrap(),
                words.next().unwrap(),
                words.next().unwrap(),
            );
            let table = table.split(['[', ':']).next().unwrap();
            *counts.entry(format!("{name} {phase} {table}")).or_default() += 1;
        }
        let want: std::collections::BTreeMap<String, usize> = [
            ("bundler-js-require cold edges", 1),
            ("bundler-js-require cold refs", 14),
            ("bundler-js-require cold symbols", 2),
            ("cjs-forms cold edges", 5),
            ("cjs-forms cold refs", 24),
            ("cjs-forms cold report", 1),
            ("cjs-forms cold symbols", 6),
            ("classic-js-require cold edges", 1),
            ("classic-js-require cold refs", 2),
            ("classic-js-require cold symbols", 2),
            ("node10-js-require cold edges", 1),
            ("node10-js-require cold refs", 14),
            ("node10-js-require cold symbols", 2),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        assert_eq!(counts, want, "commonjs-js delta counts");
    }
}
