//! The TypeScript side of a workspace project (src/extract/program.ts): tsrs programs from the project's tsconfig.json
//! files with TypeScript 5.9 option semantics (options.rs) and module resolution (resolver.rs), or one inferred program.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt::Display;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use tsrs_ast::{self as ast, Kind, Node, NodeFlags, SourceFile, SourceFileParseOptions};
use tsrs_compiler::{
    Checker, CheckerHandle, CompilerHost, Context, Program, ProgramOptions, new_program,
};
use tsrs_contentmapper::{self as contentmapper, Mapper};
use tsrs_core::arena::{Region, RegionScope};
use tsrs_core::tspath::{self, ComparePathsOptions, Path};
use tsrs_core::{
    CompilerOptions, P, ResolutionMode, Tristate, ensure_script_kind_from_file_name,
    resolve_project_reference_path,
};
use tsrs_diagnostics::Message;
use tsrs_module::{ResolutionHost, ResolvedModule, Resolver, ResolverOptions};
use tsrs_tsoptions::{
    ParsedCommandLine, new_parsed_command_line, new_tsconfig_source_file_from_file_path,
};
use tsrs_vfs::{Entries, FS, FileInfo, FileMode};

use super::options::{self, Config};
use super::resolver::{self, RawPackageJsonFlags};
use super::tslibs::{self, LIB_DIR};
use crate::lang::language_of;
use crate::npath;
use crate::reads::Reads;
use crate::workspace::WorkspaceProject;
use skim_core::keys;
use skim_core::sort::sort_by;

pub fn is_declaration(path: &str) -> bool {
    skim_core::re!(r"\.d\.[mc]?ts$").test(path)
}

/// The library file name of a path in the library directory.
fn lib_name(path: &str) -> Option<&str> {
    path.strip_prefix(LIB_DIR)
        .and_then(|r| r.strip_prefix('/'))
        .filter(|n| !n.is_empty() && !n.contains('/'))
}

/// The file system of the programs: the process's, with the embedded library files in LIB_DIR. Notes each file it reads
/// as fsx::read_utf8 reads it, and what it does not find, so facts can be bound to the texts they come from.
struct LibFs {
    os: &'static dyn FS,
    reads: Arc<Reads>,
}

impl FS for LibFs {
    fn use_case_sensitive_file_names(&self) -> bool {
        self.os.use_case_sensitive_file_names()
    }
    fn file_exists(&self, path: &str) -> bool {
        match lib_name(path) {
            Some(n) => tslibs::lib_text(n).is_some(),
            None if path.starts_with(LIB_DIR) => false,
            None => {
                let exists = self.os.file_exists(path);
                if !exists {
                    self.reads.missing(path);
                }
                exists
            }
        }
    }
    fn read_file(&self, path: &str) -> Option<String> {
        match lib_name(path) {
            Some(n) => tslibs::lib_text(n).map(str::to_string),
            None if path.starts_with(LIB_DIR) || tspath::is_network_path(path) => None,
            // the bytes once, decoded as the os file system does
            None => {
                let Ok(bytes) = std::fs::read(path) else {
                    self.reads.missing(path);
                    return None;
                };
                self.reads.text(path, &String::from_utf8_lossy(&bytes));
                Some(tsrs_vfs::internal::decode_bytes(bytes))
            }
        }
    }
    fn write_file(&self, path: &str, _: &str) -> Result<(), String> {
        Err(format!("skim does not write {path}"))
    }
    fn append_file(&self, path: &str, _: &str) -> Result<(), String> {
        Err(format!("skim does not write {path}"))
    }
    fn remove(&self, path: &str) -> Result<(), String> {
        Err(format!("skim does not remove {path}"))
    }
    fn chtimes(&self, path: &str, _: SystemTime, _: SystemTime) -> Result<(), String> {
        Err(format!("skim does not write {path}"))
    }
    fn directory_exists(&self, path: &str) -> bool {
        if path.starts_with(LIB_DIR) {
            return path == LIB_DIR;
        }
        let exists = self.os.directory_exists(path);
        if !exists {
            self.reads.missing_dir(path);
        }
        exists
    }
    fn get_accessible_entries(&self, path: &str) -> Entries {
        if path == LIB_DIR {
            let mut files: Vec<String> =
                tslibs::TS_LIBS.iter().map(|(n, _)| n.to_string()).collect();
            files.extend(tslibs::TSRS_NAMES.iter().map(|(_, n)| n.to_string()));
            files.sort();
            return Entries {
                files,
                ..Entries::default()
            };
        }
        if path.starts_with(LIB_DIR) {
            return Entries::default();
        }
        self.os.get_accessible_entries(path)
    }
    fn stat(&self, path: &str) -> Option<FileInfo> {
        if path == LIB_DIR {
            return Some(FileInfo {
                name: "tslibs".into(),
                size: 0,
                mode: FileMode::Dir,
                mod_time: None,
            });
        }
        if let Some(n) = lib_name(path) {
            return tslibs::lib_text(n).map(|t| FileInfo {
                name: n.to_string(),
                size: t.len() as i64,
                mode: FileMode::empty(),
                mod_time: None,
            });
        }
        if path.starts_with(LIB_DIR) {
            return None;
        }
        self.os.stat(path)
    }
    fn realpath(&self, path: &str) -> String {
        if path.starts_with(LIB_DIR) {
            return path.to_string();
        }
        self.os.realpath(path)
    }
}

/// The compiler host of a project's programs. Like the reference's host over the language service's document
/// registry, programs share parsed source files: a file many tsconfigs reach is read and parsed once. A tsrs parse
/// depends on nothing but its SourceFileParseOptions (the binder reads no options), so they are the key.
struct Host {
    fs: Arc<dyn FS>,
    cwd: String,
    files: Mutex<HashMap<SourceFileParseOptions, P<SourceFile>>>,
    /// Parsed tsconfig.json files by path (None: unreadable), the project's and the ones programs reference.
    configs: Mutex<HashMap<String, Option<P<ParsedCommandLine>>>>,
    raw: Arc<RawPackageJsonFlags>,
}

impl Host {
    fn command_line(&self, c: &Config) -> P<ParsedCommandLine> {
        let cs = self.fs.use_case_sensitive_file_names();
        let mut cl = new_parsed_command_line(
            c.options,
            c.file_names.clone(),
            c.project_references.clone(),
            ComparePathsOptions {
                use_case_sensitive_file_names: cs,
                current_directory: self.cwd.clone(),
            },
        );
        if !c.path.is_empty() {
            let text = self.fs.read_file(&c.path).unwrap_or_default();
            cl.config_file = Some(new_tsconfig_source_file_from_file_path(
                &c.path,
                tspath::to_path(&c.path, &self.cwd, cs),
                &text,
            ));
        }
        self.raw
            .lock()
            .unwrap()
            .insert(c.options.config_file_path.clone(), c.raw_package_json_flags);
        P::new(cl)
    }

    /// A config parsed by the project (errors are fatal there).
    fn add_config(&self, c: &Config) -> P<ParsedCommandLine> {
        let cl = self.command_line(c);
        self.configs
            .lock()
            .unwrap()
            .insert(c.path.clone(), Some(cl));
        cl
    }
}

/// Keeps tsrs_checker 7.1.0-rc.4 from a panic on "class K { x = module.exports.v; }" in JavaScript. For the name of a
/// property used in a class field or a static block it asks whether the property is declared before
/// (is_block_scoped_name_declared_before_use) and unwraps the parent of the declaration; that of the exports of module
/// is the source file, which has none. The property is found by type, so also behind another name of module. A name
/// flagged as JSDoc counts as declared before that is asked, which is the answer for such a declaration. The other
/// readers of the flag say the same of such a name with and without it. To go when the checker asks for that parent
/// without unwrapping it.
fn spare_exports_names(sf: P<SourceFile>) {
    if !ast::is_source_file_js(sf) || !sf.text().contains("exports") {
        return;
    }
    let mut todo = vec![(sf.as_node(), false)];
    while let Some((n, at_once)) = todo.pop() {
        if at_once
            && n.kind() == Kind::PropertyAccessExpression
            && let Some(name) = n
                .name()
                .filter(|n| ast::is_identifier(*n) && n.text() == "exports")
        {
            name.set_flags(name.flags() | NodeFlags::JSDoc);
        }
        let at_once = at_once
            || matches!(
                n.kind(),
                Kind::PropertyDeclaration | Kind::ClassStaticBlockDeclaration
            );
        n.for_each_child_static(&mut |c| {
            todo.push((c, at_once));
            false
        });
    }
}

impl ResolutionHost for Host {
    fn fs(&self) -> &dyn FS {
        &*self.fs
    }
    fn get_current_directory(&self) -> &str {
        &self.cwd
    }
}

impl CompilerHost for Host {
    fn fs(&self) -> &dyn FS {
        &*self.fs
    }
    fn default_library_path(&self) -> &str {
        LIB_DIR
    }
    fn get_current_directory(&self) -> &str {
        &self.cwd
    }
    fn trace(&self, _: &'static Message, _: &[&dyn Display]) {}
    fn get_source_file(&self, opts: SourceFileParseOptions) -> Option<P<SourceFile>> {
        if let Some(sf) = self.files.lock().unwrap().get(&opts) {
            return Some(*sf);
        }
        let kind = ensure_script_kind_from_file_name(&opts.file_name);
        let sf = match lib_name(&opts.file_name).and_then(tslibs::lib_text) {
            Some(text) => tsrs_parser::parse_source_file_embedded(opts.clone(), text, kind),
            None => tsrs_parser::parse_source_file_owned(
                opts.clone(),
                self.fs.read_file(&opts.file_name)?,
                kind,
            ),
        };
        spare_exports_names(sf);
        self.files.lock().unwrap().insert(opts, sf);
        Some(sf)
    }
    fn get_content_mapped_source_files(
        &self,
        opts: SourceFileParseOptions,
        mapper: &Mapper,
    ) -> Result<contentmapper::SourceFiles, contentmapper::Error> {
        tsrs_compiler::get_content_mapped_source_files_with(&*self.fs, None, opts, mapper)
    }
    fn content_mapper_project(&self) -> Option<Arc<dyn contentmapper::Project>> {
        None
    }
    /// A referenced project's config, as TypeScript 5 reads it for a program: parse errors do not stop it.
    fn get_resolved_project_reference(
        &self,
        file_name: &str,
        _: Path,
    ) -> Option<P<ParsedCommandLine>> {
        if let Some(cl) = self.configs.lock().unwrap().get(file_name) {
            return *cl;
        }
        let cl =
            options::read_tsconfig(file_name, &*self.fs, &self.cwd).map(|c| self.command_line(&c));
        self.configs
            .lock()
            .unwrap()
            .insert(file_name.to_string(), cl);
        cl
    }
}

/// The TypeScript side of one workspace project. Programs come from the discovered tsconfig.json files (each source
/// file belongs to the config in its nearest ancestor directory that lists it, as in tsserver), or from one inferred
/// program over the discovered TS/JS files when the project has no tsconfig.json. Only discovered files are project
/// files, so git-ignored and excluded files never are. Programs are created lazily.
///
/// Everything the compiler allocates for the project (configs, parsed files, programs, binder and checker data) lives
/// in the project's region, which is freed with the project: a process that loads projects again and again (a server
/// across index generations) holds what its live projects hold, not what every load ever made. Loading, binding and
/// checking run on the calling thread (single_threaded) with the region entered, and the lazily filled data of the
/// files goes to the region that owns them.
///
/// The compiler's handles (P, the programs) carry no lifetime, so nothing a project hands out may be used after the
/// project is dropped: the frontend is private to the crate, and what its callers keep (facts, units, trees) is Rust
/// data or lives no longer than the project.
pub struct Project {
    /// Absolute real path of the project directory.
    pub root: String,
    /// Logical path prefix of the project's files: "" or "<name>/".
    pub prefix: String,
    /// TS/JS source files as sorted logical paths.
    pub files: Vec<String>,
    /// Absolute paths of the tsconfig.json files that define the programs, shallowest first; empty for an inferred
    /// program.
    pub configs: Vec<String>,
    /// Non-source files the programs read from inside the project (ambient .d.ts, tsconfig.json) as sorted logical
    /// paths; they affect every file's facts.
    pub ambient_files: Vec<String>,
    /// Absolute paths of the configs outside the project the programs' configs extend, sorted.
    pub outer_files: Vec<String>,
    /// Module resolvers outside the programs by config index (declared before host: they borrow it).
    resolvers: RefCell<HashMap<usize, Box<dyn Resolver>>>,
    host: Arc<Host>,
    /// Declaration files among them that no config of a program lists: they count only where an import reaches them.
    pub loose_files: Vec<String>,
    /// What was read for this project.
    pub reads: Arc<Reads>,
    parsed: Vec<(P<ParsedCommandLine>, Config)>,
    /// The index in parsed of each project file's config.
    owner: HashMap<String, usize>,
    programs: RefCell<HashMap<usize, &'static Program>>,
    /// The programs (by config index) whose checker is held: they are not released while it is.
    checking: RefCell<HashSet<usize>>,
    resolver: resolver::ModuleResolverFactory,
    /// What a file outside the programs imports, by the config that resolves it (ModuleResolver::imported_files).
    pub(super) followed: RefCell<HashMap<(usize, String), Rc<Vec<String>>>>,
    /// Last: freed after everything that points into it.
    region: Region,
}

/// A checker of a project's program. What the checker makes goes to the project's region, so it lives and dies with
/// the project: each use (Deref) makes that region the allocation target again when another one became it since (a
/// checker of another project held on the same thread), so checkers of several projects can be used in any order.
pub struct ProjectChecker<'p> {
    handle: CheckerHandle,
    /// The scope that makes the region the target; replaced by a new one, on top, when it is no longer the innermost.
    scope: Cell<RegionScope>,
    project: &'p Project,
    program: usize,
}

impl ProjectChecker<'_> {
    fn target(&self) {
        let region = &self.project.region;
        if !tsrs_core::arena::current_region().is_some_and(|r| r.ptr_eq(region)) {
            drop(self.scope.replace(region.enter()));
        }
    }
}

impl Drop for ProjectChecker<'_> {
    fn drop(&mut self) {
        self.project.checking.borrow_mut().remove(&self.program);
    }
}

impl std::ops::Deref for ProjectChecker<'_> {
    type Target = Checker;
    fn deref(&self) -> &Checker {
        self.target();
        &self.handle
    }
}

impl std::ops::DerefMut for ProjectChecker<'_> {
    fn deref_mut(&mut self) -> &mut Checker {
        self.target();
        &mut self.handle
    }
}

impl Project {
    pub fn load(project: &WorkspaceProject, discovered: &[String]) -> Result<Project, String> {
        let root = project.root.clone();
        let prefix = project.prefix.clone();
        // the current directory of every resolution is the project root, never the process's: an inferred program's
        // automatic type roots are looked up from it, so the facts of a root do not depend on where skim was started.
        // Only diagnostics name paths relative to the process's directory.
        let cwd = root.clone();
        let region = Region::new(1 << 20);
        let _scope = region.enter();
        let reads = Arc::new(Reads::new(&root));
        let host = Arc::new(Host {
            fs: Arc::new(tsrs_vfs::cachedvfs::from(LibFs {
                os: tsrs_vfs::osvfs::fs(),
                reads: Arc::clone(&reads),
            })),
            cwd: cwd.clone(),
            files: Mutex::default(),
            configs: Mutex::default(),
            raw: Arc::default(),
        });
        let fs = &*host.fs;
        let rel_path = |f: &str| rel_path(&root, &prefix, f);
        let known: HashSet<String> = discovered.iter().map(|f| format!("{prefix}{f}")).collect();
        let is_source_path =
            |rel: &str| known.contains(rel) && language_of(rel).is_some() && !is_declaration(rel);
        let depth = |config: Option<&String>| {
            config.map_or(0, |c| npath::relative(&root, c).split('/').count())
        };

        // every tsconfig.json, and the configs they reference (a solution config with files: [] names its projects
        // only through references, e.g. tsconfig.app.json), followed transitively; configs outside the project are not
        // read
        let mut parsed_by_path: HashMap<String, Config> = HashMap::new();
        let mut pending: Vec<String> = discovered
            .iter()
            .filter(|f| *f == "tsconfig.json" || f.ends_with("/tsconfig.json"))
            .map(|f| npath::join(&[&root, f]))
            .collect();
        while let Some(path) = pending.pop() {
            if parsed_by_path.contains_key(&path)
                || rel_path(&path).is_none()
                || !fs.file_exists(&path)
            {
                continue;
            }
            // one that is gone by now is told as such
            let config = options::parse_tsconfig(&path, fs, &cwd, &npath::cwd()).map_err(|e| {
                crate::fsx::stat(std::path::Path::new(&path))
                    .err()
                    .unwrap_or(e)
            })?;
            pending.extend(
                config
                    .project_references
                    .iter()
                    .map(resolve_project_reference_path),
            );
            parsed_by_path.insert(path, config);
        }
        let configs = sort_by(parsed_by_path.keys().cloned().collect(), |p| {
            keys![depth(Some(p)), p]
        });
        let parsed_configs: Vec<Config> = if !configs.is_empty() {
            configs
                .iter()
                .map(|c| parsed_by_path.remove(c).unwrap())
                .collect()
        } else {
            let inferred: Vec<String> = discovered
                .iter()
                .filter(|f| is_source_path(&format!("{prefix}{f}")))
                .cloned()
                .collect();
            if inferred.is_empty() {
                Vec::new()
            } else {
                vec![options::inferred_config(&root, &inferred, fs)]
            }
        };

        // Like tsserver, a file belongs to the config in its nearest ancestor directory that includes it; a file only
        // configs elsewhere include (e.g. via "../src") goes to the shallowest of those.
        let mut owner: HashMap<String, usize> = HashMap::new();
        let mut rank: HashMap<String, i64> = HashMap::new();
        for (i, parsed) in parsed_configs.iter().enumerate() {
            let config_dir = configs
                .get(i)
                .map_or_else(|| root.clone(), |c| npath::dirname(c));
            for f in &parsed.file_names {
                let Some(rel) = rel_path(f).filter(|r| is_source_path(r)) else {
                    continue;
                };
                let above = !npath::relative(&config_dir, f).starts_with("../");
                let r = if above {
                    depth(configs.get(i)) as i64
                } else {
                    -1
                };
                if !owner.contains_key(&rel) || r > rank[&rel] {
                    owner.insert(rel.clone(), i);
                    rank.insert(rel, r);
                }
            }
        }
        let files = sort_by(owner.keys().cloned().collect(), |f| keys![f]);
        let mut ambient: HashSet<String> = configs.iter().filter_map(|c| rel_path(c)).collect();
        let owners: HashSet<usize> = owner.values().copied().collect();
        for &i in &owners {
            for f in &parsed_configs[i].file_names {
                if let Some(rel) = rel_path(f).filter(|r| {
                    !owner.contains_key(r) && !r.split('/').any(|s| s == "node_modules")
                }) {
                    ambient.insert(rel);
                }
            }
        }
        // an import reaches a declaration file no config lists, and what it declares can be global
        let mut loose_files = Vec::new();
        if !owners.is_empty() {
            for f in known.iter().filter(|f| is_declaration(f)) {
                if ambient.insert(f.clone()) {
                    loose_files.push(f.clone());
                }
            }
            loose_files.sort();
        }
        // the configs extend other configs (a sibling, a package's, one above the project): every file read so far is a
        // config or one it extends
        let mut outer_files: Vec<String> = Vec::new();
        for (abs, _) in reads.texts() {
            match rel_path(&abs) {
                Some(rel) => {
                    ambient.insert(rel);
                }
                None => outer_files.push(abs),
            }
        }
        outer_files.sort();
        let ambient_files = sort_by(ambient.into_iter().collect(), |f| keys![f]);
        let parsed = parsed_configs
            .into_iter()
            .map(|c| (host.add_config(&c), c))
            .collect();
        let resolver = resolver::module_resolver_factory(Arc::clone(&host.raw));
        Ok(Project {
            root,
            prefix,
            files,
            configs,
            ambient_files,
            outer_files,
            resolvers: RefCell::default(),
            host,
            loose_files,
            reads,
            parsed,
            owner,
            programs: RefCell::default(),
            checking: RefCell::default(),
            resolver,
            followed: RefCell::default(),
            region,
        })
    }

    fn owner_of(&self, file: &str) -> Result<usize, String> {
        self.owner
            .get(file)
            .copied()
            .ok_or_else(|| format!("not a project file: {file}"))
    }

    pub fn is_project_file(&self, file: &str) -> bool {
        self.owner.contains_key(file)
    }

    /// Compiler options of the config that owns a project file; does not create the program.
    pub fn options(&self, file: &str) -> Result<P<CompilerOptions>, String> {
        Ok(self.parsed[self.owner_of(file)?].1.options)
    }

    /// Not handed out: release_program frees it, which a caller's reference would not keep from happening.
    fn program(&self, file: &str) -> Result<&Program, String> {
        let i = self.owner_of(file)?;
        if let Some(p) = self.programs.borrow().get(&i) {
            return Ok(p);
        }
        let _scope = self.region.enter();
        let mut o = ProgramOptions::new(
            self.parsed[i].0,
            Arc::clone(&self.host) as Arc<dyn CompilerHost>,
        );
        // as in tsserver, a referenced project is read from its sources, not from its (usually unbuilt) .d.ts output
        o.use_source_of_project_reference = true;
        // one checker, and binding in a fixed order (the binder's symbol ids are observable)
        o.single_threaded = Tristate::True;
        o.create_module_resolver = Some(Arc::clone(&self.resolver));
        let program = new_program(&Context::background(), o).map_err(|e| format!("{e:?}"))?;
        self.programs.borrow_mut().insert(i, program);
        Ok(program)
    }

    /// Resolves a module name from a project file with the options of its config, as ts.resolveModuleName with one
    /// resolution cache per config does (no program needed). None when it does not resolve.
    pub fn resolve_module(
        &self,
        file: &str,
        specifier: &str,
        mode: ResolutionMode,
    ) -> Result<Option<P<ResolvedModule>>, String> {
        self.resolve_from(file, &self.abs_path(file)?, specifier, mode)
    }

    /// resolve_module for an import in the file containing, which may be outside the programs, with the options file has.
    pub fn resolve_from(
        &self,
        file: &str,
        containing: &str,
        specifier: &str,
        mode: ResolutionMode,
    ) -> Result<Option<P<ResolvedModule>>, String> {
        let i = self.owner_of(file)?;
        let _scope = self.region.enter();
        let mut resolvers = self.resolvers.borrow_mut();
        let r = resolvers.entry(i).or_insert_with(|| {
            // SAFETY: the resolvers are dropped before the host (field order, and Drop clears them first).
            let host: &'static dyn ResolutionHost = unsafe { &*Arc::as_ptr(&self.host) };
            (self.resolver)(ResolverOptions::new(host, self.parsed[i].1.options))
        });
        let (m, _) = r.resolve_module_name(specifier, containing, mode, None)?;
        Ok(m.is_resolved().then_some(m))
    }

    /// Whether the "paths" of a project file's config map a module name.
    pub fn maps(&self, file: &str, specifier: &str) -> Result<bool, String> {
        let options = self.options(file)?;
        let patterns = tsrs_module::try_parse_patterns(options.paths.as_deref());
        Ok(tsrs_module::match_pattern_or_exact(&patterns, specifier).is_valid())
    }

    /// The file system of the programs.
    pub fn fs(&self) -> &dyn FS {
        &*self.host.fs
    }

    /// Position of the config owning a project file among the programs; files of one program share it.
    pub fn program_index(&self, file: &str) -> Result<usize, String> {
        self.owner_of(file)
    }

    /// The module format of an import or require at a location in a project file, as its program sees it.
    pub fn mode_for_usage_location(
        &self,
        file: &str,
        sf: P<SourceFile>,
        location: P<Node>,
    ) -> Result<ResolutionMode, String> {
        Ok(self
            .program(file)?
            .get_mode_for_usage_location(sf, location))
    }

    /// Drops the program owning a file and its checker (the next use creates them again), so a caller going through
    /// the files program by program holds one checker at a time. The parsed source files and what the checker made
    /// stay in the project's region. Panics while a checker of the program is held.
    pub fn release_program(&self, file: &str) {
        let Some(i) = self.owner.get(file) else {
            return;
        };
        assert!(
            !self.checking.borrow().contains(i),
            "release_program({file}) while a checker of its program is held"
        );
        if let Some(p) = self.programs.borrow_mut().remove(i) {
            let _scope = self.region.enter();
            // SAFETY: the program came from new_program and shares no data with another program version; no checker
            // of it is held (checked above), and no reference to it left this project (program is private).
            unsafe { tsrs_compiler::free_unshared_program(p) };
        }
    }

    /// sha256 of a project file's text as fsx::read_utf8 reads it, from when the programs read it; None when they
    /// have not.
    pub fn source_hash(&self, file: &str) -> Result<Option<String>, String> {
        Ok(self.reads.hash(&self.abs_path(file)?))
    }

    pub fn source_file(&self, file: &str) -> Result<P<SourceFile>, String> {
        self.program(file)?
            .get_source_file(&self.abs_path(file)?)
            .ok_or_else(|| format!("source file missing from program: {file}"))
    }

    /// The checker of the program owning a file; one checker of a program at a time.
    pub fn checker(&self, file: &str) -> Result<ProjectChecker<'_>, String> {
        let i = self.owner_of(file)?;
        let program = self.program(file)?;
        // the program's checker is a lock that is not reentrant: a second one on this thread would wait forever
        if !self.checking.borrow_mut().insert(i) {
            return Err(format!(
                "a checker of the program of {file} is already held"
            ));
        }
        let scope = self.region.enter();
        Ok(ProjectChecker {
            handle: program.get_type_checker(&Context::background()),
            scope: Cell::new(scope),
            project: self,
            program: i,
        })
    }

    /// Logical path of an absolute file name, or None when it lies outside the project.
    pub fn rel_path(&self, file_name: &str) -> Option<String> {
        rel_path(&self.root, &self.prefix, file_name)
    }

    /// Absolute path of a logical path of this project.
    pub fn abs_path(&self, file: &str) -> Result<String, String> {
        match file.strip_prefix(self.prefix.as_str()) {
            Some(rest) => Ok(npath::join(&[&self.root, rest])),
            None => Err(format!("not a file of this project: {file}")),
        }
    }

    /// Absolute path of a modules::outside_file.
    pub fn outside_path(&self, path: &str) -> String {
        outside_path(&self.root, &self.prefix, path)
    }

    /// Machine-independent path for any file: logical, "node_modules/...", or a lib file name.
    pub fn display_path(&self, file_name: &str) -> String {
        if let Some(n) = lib_name(file_name) {
            return tslibs::ts5_name(n).to_string();
        }
        if let Some(i) = file_name.rfind("/node_modules/") {
            return file_name[i + 1..].to_string();
        }
        self.rel_path(file_name)
            .unwrap_or_else(|| npath::relative(&self.root, file_name))
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _scope = self.region.enter();
        self.resolvers.borrow_mut().clear();
        for (_, p) in self.programs.borrow_mut().drain() {
            // SAFETY: as in release_program; the project is going away with every use of its programs.
            unsafe { tsrs_compiler::free_unshared_program(p) };
        }
    }
}

/// See Project::outside_path.
pub fn outside_path(root: &str, prefix: &str, path: &str) -> String {
    npath::join(&[root, path.strip_prefix(prefix).unwrap_or(path)])
}

fn rel_path(root: &str, prefix: &str, file_name: &str) -> Option<String> {
    if file_name.starts_with(LIB_DIR) {
        return None;
    }
    let rel = npath::relative(root, file_name);
    if rel.starts_with("../") || rel == ".." || npath::is_absolute(&rel) {
        None
    } else {
        Some(format!("{prefix}{rel}"))
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;
    use crate::tmpdir::TmpDir;
    use crate::workspace::{discover_files, load_workspace};
    use skim_core::js::{self, Object, Value};

    /// The reference's dump of a project (yp/projgen.ts).
    fn dump(p: &Project, dir: &str) -> Value {
        let rel = |f: &str| npath::relative(dir, f);
        let strs = |v: &[String]| Value::Array(v.iter().cloned().map(Value::String).collect());
        let mut owners = Object::new();
        let mut options = Object::new();
        let mut programs = Object::new();
        let mut source_files = Object::new();
        for f in &p.files {
            let i = p.program_index(f).unwrap();
            owners.insert(f.clone(), Value::Number(i as f64));
            let ts5 = &p.parsed[i].1.ts5;
            let mut o = Object::new();
            for k in [
                "target",
                "module",
                "moduleResolution",
                "strict",
                "allowJs",
                "composite",
            ] {
                o.insert(
                    k.into(),
                    ts5.get(k).cloned().flatten().unwrap_or(Value::Null),
                );
            }
            let path = &p.options(f).unwrap().config_file_path;
            o.insert(
                "configFilePath".into(),
                if path.is_empty() {
                    Value::Null
                } else {
                    Value::String(rel(path))
                },
            );
            options.insert(f.clone(), Value::Object(o));
            if programs.get(&i.to_string()).is_none() {
                let mut files: Vec<String> = p
                    .program(f)
                    .unwrap()
                    .get_source_files()
                    .iter()
                    .map(|s| {
                        if lib_name(s.file_name()).is_some() {
                            p.display_path(s.file_name())
                        } else {
                            rel(s.file_name())
                        }
                    })
                    .filter(|x| !x.starts_with("../"))
                    .collect();
                js::sort_strings(&mut files);
                programs.insert(i.to_string(), strs(&files));
            }
            source_files.insert(
                f.clone(),
                Value::String(match p.source_file(f) {
                    Ok(sf) => rel(sf.file_name()),
                    Err(e) => format!("ERR {e}"),
                }),
            );
        }
        let mut o = Object::new();
        o.insert("files".into(), strs(&p.files));
        o.insert(
            "configs".into(),
            Value::Array(p.configs.iter().map(|c| Value::String(rel(c))).collect()),
        );
        o.insert("ambientFiles".into(), strs(&p.ambient_files));
        o.insert("owners".into(), Value::Object(owners));
        o.insert("options".into(), Value::Object(options));
        o.insert("programs".into(), Value::Object(programs));
        o.insert("sourceFiles".into(), Value::Object(source_files));
        Value::Object(o)
    }

    /// What a project's compiler allocates is freed with the project: loading, checking and dropping the same project
    /// again and again leaves the thread's own arena where the first round left it.
    #[test]
    fn a_dropped_project_gives_back_what_its_compiler_allocated() {
        let tmp = TmpDir::new("proj-region");
        let dir = std::fs::canonicalize(&tmp)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        std::fs::write(
            format!("{dir}/tsconfig.json"),
            r#"{"compilerOptions": {"strict": true}}"#,
        )
        .unwrap();
        std::fs::write(
            format!("{dir}/a.ts"),
            "export const total = [1, 2, 3].map((n) => n * 2).reduce((a, b) => a + b, 0);\n",
        )
        .unwrap();
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        let ws = load_workspace(&dir).unwrap();
        let wp = &ws.projects[0];
        let discovered = discover_files(&ws, wp).unwrap();
        let round = || {
            let p = Project::load(wp, &discovered).unwrap();
            let sf = p.source_file("a.ts").unwrap();
            let decl = sf.as_node().statements()[0];
            let mut c = p.checker("a.ts").unwrap();
            let ty = c.get_type_at_location(decl);
            let shown = c.type_to_string_exported(ty);
            drop(c);
            (shown, p.region.used_bytes())
        };
        let (first, held) = round();
        let after_first = tsrs_core::ptr::arena_used_bytes();
        for _ in 0..3 {
            assert_eq!(round().0, first);
        }
        let grown = tsrs_core::ptr::arena_used_bytes() - after_first;
        assert!(
            grown < 16 << 10,
            "the thread arena grew by {grown} bytes over three rounds"
        );
        assert!(
            held > 32 << 10,
            "the project's region holds its compiler data ({held} bytes)"
        );
    }

    /// A one-file project with a tsconfig.json, in its own git root.
    fn one_file_project(tmp: &TmpDir, file: &str, text: &str) -> Project {
        let dir = tmp.str();
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            format!("{dir}/tsconfig.json"),
            r#"{"compilerOptions": {"strict": true, "target": "ES2022"}}"#,
        )
        .unwrap();
        std::fs::write(format!("{dir}/{file}"), text).unwrap();
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        let ws = load_workspace(dir).unwrap();
        let wp = &ws.projects[0];
        Project::load(wp, &discover_files(&ws, wp).unwrap()).unwrap()
    }

    /// Checkers of two projects held on one thread (one directly, one through Checkers) are used in any order, and each
    /// one's data goes to its own project: using the first after taking the second leaves the second's region as it
    /// was, and dropping the second project leaves the first one's checker working.
    #[test]
    fn interleaved_checkers_of_two_projects_allocate_in_their_own_regions() {
        let (ta, tb) = (
            TmpDir::canonical("proj-two-a"),
            TmpDir::canonical("proj-two-b"),
        );
        let a = one_file_project(
            &ta,
            "a.ts",
            "export const a = [1, 2].map((n) => `${n}`);\nexport const c = { k: [a] };\n",
        );
        let b = one_file_project(&tb, "b.ts", "export const b = new Map([[1, true]]);\n");
        // the name of the i-th statement's (a const declaration's) variable
        let name = |p: &Project, f: &str, i: usize| {
            let st = p.source_file(f).unwrap().as_node().statements()[i];
            let list = st.as_variable_statement().declaration_list;
            let d = list.as_variable_declaration_list().declarations.nodes()[0];
            super::super::util::decl_name(d).unwrap()
        };
        let shown = |c: &mut ProjectChecker, n: P<Node>| {
            let ty = c.get_type_at_location(n);
            c.type_to_string_exported(ty)
        };
        let mut ca = a.checker("a.ts").unwrap();
        let cxb = super::super::symbols::Checkers::new(&b);
        let cb = cxb.of("b.ts").unwrap();
        let held_b = b.region.used_bytes();
        let held_a = a.region.used_bytes();
        assert_eq!(shown(&mut ca, name(&a, "a.ts", 0)), "string[]");
        assert!(
            a.region.used_bytes() > held_a,
            "the first project's checker allocated nothing in its region"
        );
        assert_eq!(
            b.region.used_bytes(),
            held_b,
            "the first project's checker allocated in the second's region"
        );
        let ty = cb.c().get_type_at_location(name(&b, "b.ts", 0));
        assert_eq!(cb.c().type_to_string_exported(ty), "Map<number, boolean>");
        drop(cxb);
        drop(b);
        assert_eq!(shown(&mut ca, name(&a, "a.ts", 1)), "{ k: string[][]; }");
    }

    /// A program is not released while its checker is held, and a second checker of it is an error, not a deadlock.
    #[test]
    fn a_held_checker_keeps_its_program() {
        let tmp = TmpDir::canonical("proj-held");
        let p = one_file_project(&tmp, "a.ts", "export const a = 1;\n");
        let c = p.checker("a.ts").unwrap();
        assert!(p.checker("a.ts").is_err());
        let released =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.release_program("a.ts")));
        assert!(
            released.is_err(),
            "the program was released under its checker"
        );
        drop(c);
        p.release_program("a.ts");
        assert!(p.checker("a.ts").is_ok());
    }

    /// Projects, configs, ambient files, owners, options, program files and source files of synthetic workspaces
    /// against the reference's loadProject (tests/fixtures/projects.json from yp/projgen.ts).
    #[test]
    fn projects_match_reference() {
        let cases = js::parse_json(include_str!("../../tests/fixtures/projects.json")).unwrap();
        let mut failures = Vec::new();
        for sc in cases.as_array().unwrap() {
            let sc = sc.as_object().unwrap();
            let name = sc.get("name").unwrap().as_str().unwrap();
            let tmp = TmpDir::new(&format!("proj-{name}"));
            let dir = std::fs::canonicalize(&tmp)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            for (p, c) in sc.get("files").unwrap().as_object().unwrap().iter() {
                let path = std::path::Path::new(&dir).join(&p);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, c.as_str().unwrap()).unwrap();
            }
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            let ws = load_workspace(&dir).unwrap();
            let got: Vec<Value> = ws
                .projects
                .iter()
                .map(|wp| {
                    let mut v = match Project::load(wp, &discover_files(&ws, wp).unwrap()) {
                        Ok(p) => dump(&p, &dir),
                        Err(e) => {
                            let mut o = Object::new();
                            o.insert("error".into(), Value::String(e.replace(&dir, "<D>")));
                            Value::Object(o)
                        }
                    };
                    if let Value::Object(o) = &mut v {
                        o.insert("name".into(), Value::str(wp.name.clone()));
                    }
                    v
                })
                .collect();
            let want = sc.get("projects").unwrap();
            if Value::Array(got.clone()) != *want {
                failures.push(format!(
                    "{name}\n  got  {}\n  want {}",
                    Value::Array(got).to_json(),
                    want.to_json()
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
