//! Node10 and Classic module resolution with TypeScript 5.9 semantics for tsrs programs.
//!
//! tsrs resolves every "node10" and "classic" program as "bundler". skim's options contract keeps the TypeScript 5
//! resolution kind in `CompilerOptions::module_resolution`, and this resolver (installed through
//! `ProgramOptions::create_module_resolver`) honours it: Node10 and Classic requests take the paths below, every
//! other kind goes to the default tsrs resolver unchanged. TypeScript's `lib` replacement lookups
//! (`@typescript/lib-*`) always resolve as Node10 without the program's options, as in TypeScript 5.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use tsrs_core::semver::{self, Version};
use tsrs_core::tspath::{self, ComparePathsOptions};
use tsrs_core::{
    CompilerOptions, ModuleKind, ModuleResolutionKind, P, ResolutionMode, Tristate, alloc_str,
};
use tsrs_module::{
    DefaultResolver, DiagAndArgs, PackageId, ResolutionData, ResolutionHost, ResolvedModule,
    ResolvedModuleBuilder, ResolvedProjectReference, ResolvedTypeReferenceDirective, Resolver,
    ResolverOptions,
};
use tsrs_vfs::FS;

use crate::js::{self, Value};

const EXT_TS: u8 = 1;
const EXT_JS: u8 = 2;
const EXT_DTS: u8 = 4;
const EXT_JSON: u8 = 8;
const TYPES: u8 = EXT_TS | EXT_DTS;

const F_IMPORTS: u8 = 2;
const F_SELF_NAME: u8 = 4;
const F_EXPORTS: u8 = 8;
const F_TRAILERS: u8 = 16;
const F_ALL: u8 = F_IMPORTS | F_SELF_NAME | F_EXPORTS | F_TRAILERS;

const INFERRED_TYPES_CONTAINING_FILE: &str = "__inferred type names__.ts";
const LIB_LOOKUP_PREFIX: &str = "__lib_node_modules_lookup_";

static TS_VERSION: OnceLock<Version> = OnceLock::new();

fn ts_version() -> &'static Version {
    TS_VERSION.get_or_init(|| semver::must_parse(crate::extract::TS_VERSION))
}

/// The raw `resolvePackageJsonExports`/`resolvePackageJsonImports` of each config (by config file path), which
/// TypeScript 5 reads for type reference directives although its computed value for Node10 and Classic is false.
pub type RawPackageJsonFlags = Mutex<HashMap<String, (Tristate, Tristate)>>;

pub type ModuleResolverFactory =
    Arc<dyn Fn(ResolverOptions<'static>) -> Box<dyn Resolver> + Send + Sync>;

/// The `create_module_resolver` hook of every skim program.
pub fn module_resolver_factory(raw: Arc<RawPackageJsonFlags>) -> ModuleResolverFactory {
    Arc::new(move |opts: ResolverOptions<'static>| -> Box<dyn Resolver> {
        let host = opts.host;
        let options = opts.compiler_options;
        Box::new(SkimResolver {
            inner: tsrs_module::new_resolver(opts).with_shared_paths(),
            host,
            options,
            raw: Arc::clone(&raw),
            lib_options: CompilerOptions::default(),
            packages: Mutex::default(),
            modules: Mutex::default(),
            type_refs: Mutex::default(),
        })
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Node10,
    Classic,
}

fn kind_of(o: &CompilerOptions) -> Option<Kind> {
    match o.module_resolution {
        ModuleResolutionKind::NODE10 => Some(Kind::Node10),
        ModuleResolutionKind::CLASSIC => Some(Kind::Classic),
        _ => None,
    }
}

type CacheKey = (String, i32, String, usize);

struct SkimResolver {
    inner: DefaultResolver<'static>,
    host: &'static dyn ResolutionHost,
    options: P<CompilerOptions>,
    raw: Arc<RawPackageJsonFlags>,
    lib_options: CompilerOptions,
    packages: Mutex<HashMap<String, Option<Arc<PackageJson>>>>,
    modules: Mutex<HashMap<CacheKey, P<ResolvedModule>>>,
    type_refs: Mutex<HashMap<CacheKey, P<ResolvedTypeReferenceDirective>>>,
}

impl SkimResolver {
    fn env(&self) -> Env<'_> {
        let fs = self.host.fs();
        Env {
            fs,
            cwd: self.host.get_current_directory(),
            case_sensitive: fs.use_case_sensitive_file_names(),
            packages: &self.packages,
        }
    }

    fn options_for(&self, redirected: Option<&dyn ResolvedProjectReference>) -> P<CompilerOptions> {
        redirected
            .and_then(|r| r.compiler_options())
            .unwrap_or(self.options)
    }

    fn is_lib_lookup(name: &str, containing_file: &str) -> bool {
        name.starts_with("@typescript/lib-")
            && tspath::get_base_file_name(containing_file).starts_with(LIB_LOOKUP_PREFIX)
    }

    fn resolve_in(
        &self,
        o: &CompilerOptions,
        kind: Kind,
        name: &str,
        dir: &str,
        mode: ResolutionMode,
    ) -> P<ResolvedModule> {
        let key = (
            name.to_string(),
            mode.0,
            dir.to_string(),
            o as *const CompilerOptions as usize,
        );
        if let Some(hit) = self.modules.lock().unwrap().get(&key) {
            return *hit;
        }
        let env = self.env();
        let result = match kind {
            Kind::Node10 => node10_module(&env, o, name, dir, mode),
            Kind::Classic => classic_module(&env, o, name, dir),
        };
        let resolved = P::new(to_resolved_module(result));
        self.modules.lock().unwrap().insert(key, resolved);
        resolved
    }
}

impl Resolver for SkimResolver {
    fn resolve_module_name(
        &self,
        module_name: &str,
        containing_file: &str,
        resolution_mode: ResolutionMode,
        redirected_reference: Option<&dyn ResolvedProjectReference>,
    ) -> Result<(P<ResolvedModule>, Vec<DiagAndArgs>), String> {
        if Self::is_lib_lookup(module_name, containing_file) {
            let dir = tspath::get_directory_path(containing_file);
            return Ok((
                self.resolve_in(
                    &self.lib_options,
                    Kind::Node10,
                    module_name,
                    &dir,
                    ModuleKind::NONE,
                ),
                Vec::new(),
            ));
        }
        let o = self.options_for(redirected_reference);
        match kind_of(&o) {
            Some(kind) => {
                let dir = tspath::get_directory_path(containing_file);
                Ok((
                    self.resolve_in(&o, kind, module_name, &dir, resolution_mode),
                    Vec::new(),
                ))
            }
            None => self.inner.resolve_module_name(
                module_name,
                containing_file,
                resolution_mode,
                redirected_reference,
            ),
        }
    }

    fn resolve_module_name_from_directory(
        &self,
        module_name: &str,
        containing_directory: &str,
        resolution_mode: ResolutionMode,
    ) -> Result<(P<ResolvedModule>, Vec<DiagAndArgs>), String> {
        match kind_of(&self.options) {
            Some(kind) => Ok((
                self.resolve_in(
                    &self.options.clone(),
                    kind,
                    module_name,
                    containing_directory,
                    resolution_mode,
                ),
                Vec::new(),
            )),
            None => self.inner.resolve_module_name_from_directory(
                module_name,
                containing_directory,
                resolution_mode,
            ),
        }
    }

    fn resolve_type_reference_directive(
        &self,
        name: &str,
        containing_file: &str,
        resolution_mode: ResolutionMode,
        redirected_reference: Option<&dyn ResolvedProjectReference>,
    ) -> (P<ResolvedTypeReferenceDirective>, Vec<DiagAndArgs>) {
        let o = self.options_for(redirected_reference);
        let Some(kind) = kind_of(&o) else {
            return self.inner.resolve_type_reference_directive(
                name,
                containing_file,
                resolution_mode,
                redirected_reference,
            );
        };
        let dir = tspath::get_directory_path(containing_file);
        let key = (
            format!("{name}\u{0}{containing_file}"),
            resolution_mode.0,
            dir,
            &*o as *const CompilerOptions as usize,
        );
        if let Some(hit) = self.type_refs.lock().unwrap().get(&key) {
            return (*hit, Vec::new());
        }
        let raw = self
            .raw
            .lock()
            .unwrap()
            .get(&o.config_file_path)
            .copied()
            .unwrap_or_default();
        let env = self.env();
        let resolved = P::new(type_reference(
            &env,
            &o,
            kind,
            raw,
            name,
            (!containing_file.is_empty()).then_some(containing_file),
            resolution_mode,
        ));
        self.type_refs.lock().unwrap().insert(key, resolved);
        (resolved, Vec::new())
    }

    fn get_resolution_data(&self) -> P<ResolutionData> {
        self.inner.get_resolution_data()
    }
}

struct Env<'a> {
    fs: &'a dyn FS,
    cwd: &'a str,
    case_sensitive: bool,
    packages: &'a Mutex<HashMap<String, Option<Arc<PackageJson>>>>,
}

/// A package.json as TypeScript reads it (JSON.parse, else the lenient tsconfig parser, else {}), with the values
/// TypeScript caches on it.
struct PackageJson {
    content: Value,
    version_paths: OnceLock<Option<Value>>,
    peer_dependencies: OnceLock<Option<String>>,
}

#[derive(Clone)]
struct PackageInfo {
    dir: String,
    contents: Arc<PackageJson>,
}

impl PackageInfo {
    fn field(&self, name: &str) -> Option<&Value> {
        own(&self.contents.content, name)
    }

    fn string_field(&self, name: &str) -> Option<&str> {
        self.field(name).and_then(Value::as_str)
    }
}

#[derive(Clone)]
struct OwnedPackageId {
    name: String,
    sub_module_name: String,
    version: String,
    peer_dependencies: String,
}

/// TypeScript's PathAndExtension and Resolved in one: `package_id` is None for a PathAndExtension.
#[derive(Clone)]
struct Res {
    path: String,
    ext: String,
    package_id: Option<OwnedPackageId>,
    ts_ext: bool,
    original_path: Option<String>,
}

fn res(path: String, ext: &str, ts_ext: bool) -> Res {
    Res {
        path,
        ext: ext.to_string(),
        package_id: None,
        ts_ext,
        original_path: None,
    }
}

fn to_resolved_module(result: Option<(Res, bool)>) -> ResolvedModule {
    let Some((r, external)) = result else {
        return ResolvedModule::default();
    };
    ResolvedModuleBuilder {
        resolved_file_name: alloc_str(&r.path),
        original_path: r.original_path.as_deref().map_or("", alloc_str),
        extension: alloc_str(&r.ext),
        resolved_using_ts_extension: r.ts_ext,
        package_id: r.package_id.as_ref().map(to_package_id).unwrap_or_default(),
        is_external_library_import: external,
        ..Default::default()
    }
    .finish()
}

fn to_package_id(p: &OwnedPackageId) -> PackageId {
    PackageId {
        name: alloc_str(&p.name),
        sub_module_name: alloc_str(&p.sub_module_name),
        version: alloc_str(&p.version),
        peer_dependencies: alloc_str(&p.peer_dependencies),
    }
}

// ---- JS value helpers (package.json fields are read with JS property semantics) ----

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0 && !n.is_nan(),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn is_object(v: &Value) -> bool {
    matches!(v, Value::Object(_) | Value::Array(_))
}

fn own_keys(v: &Value) -> Vec<String> {
    match v {
        Value::Object(o) => o.keys(),
        Value::Array(a) => (0..a.len()).map(|i| i.to_string()).collect(),
        Value::String(s) => (0..s.encode_utf16().count())
            .map(|i| i.to_string())
            .collect(),
        _ => Vec::new(),
    }
}

fn own<'v>(v: &'v Value, key: &str) -> Option<&'v Value> {
    match v {
        Value::Object(o) => o.get(key),
        Value::Array(a) => key
            .parse::<usize>()
            .ok()
            .filter(|i| i.to_string() == key)
            .and_then(|i| a.get(i)),
        _ => None,
    }
}

/// The elements TypeScript's forEach visits in a paths substitution list (an array; a string's characters).
fn substitutions(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a.iter().map(js::to_display).collect(),
        Some(Value::String(s)) => s.chars().map(String::from).collect(),
        _ => Vec::new(),
    }
}

/// String.prototype.replace with a string replacement (its $ patterns), of the first or of every "*".
fn js_replace_star(s: &str, replacement: &str, all: bool) -> String {
    let mut out = String::new();
    let mut rest = s;
    let mut consumed = 0;
    while let Some(i) = rest.find('*') {
        let at = consumed + i;
        out.push_str(&rest[..i]);
        expand_replacement(&mut out, replacement, &s[..at], &s[at + 1..]);
        rest = &rest[i + 1..];
        consumed = at + 1;
        if !all {
            break;
        }
    }
    out.push_str(rest);
    out
}

fn expand_replacement(out: &mut String, replacement: &str, before: &str, after: &str) {
    let mut chars = replacement.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('$') => {
                out.push('$');
                chars.next();
            }
            Some('&') => {
                out.push('*');
                chars.next();
            }
            Some('\u{60}') => {
                out.push_str(before);
                chars.next();
            }
            Some('\'') => {
                out.push_str(after);
                chars.next();
            }
            _ => out.push('$'),
        }
    }
}

// ---- path helpers ----

fn file_extension_is(path: &str, ext: &str) -> bool {
    path.len() > ext.len() && path.ends_with(ext)
}

const EXTENSIONS_TO_REMOVE: &[&str] = &[
    ".d.ts", ".d.mts", ".d.cts", ".mjs", ".mts", ".cjs", ".cts", ".ts", ".js", ".tsx", ".jsx",
    ".json",
];
const TS_IMPLEMENTATION_EXTENSIONS: &[&str] = &[".ts", ".cts", ".mts", ".tsx"];
const DECLARATION_EXTENSIONS: &[&str] = &[".d.ts", ".d.cts", ".d.mts"];
const TS_EXTENSIONS_FOR_EXTRACT: &[&str] =
    &[".d.ts", ".d.cts", ".d.mts", ".cts", ".mts", ".ts", ".tsx"];

fn extension_from_path(path: &str) -> Option<&'static str> {
    EXTENSIONS_TO_REMOVE
        .iter()
        .copied()
        .find(|e| file_extension_is(path, e))
}

fn remove_file_extension(path: &str) -> &str {
    extension_from_path(path).map_or(path, |e| &path[..path.len() - e.len()])
}

fn extension_is_ok(extensions: u8, ext: &str) -> bool {
    (extensions & EXT_JS != 0 && matches!(ext, ".js" | ".jsx" | ".mjs" | ".cjs"))
        || (extensions & EXT_TS != 0 && matches!(ext, ".ts" | ".tsx" | ".mts" | ".cts"))
        || (extensions & EXT_DTS != 0 && matches!(ext, ".d.ts" | ".d.mts" | ".d.cts"))
        || (extensions & EXT_JSON != 0 && ext == ".json")
}

fn path_contains_node_modules(path: &str) -> bool {
    path.contains("/node_modules/")
}

fn ancestors(dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut d = dir.to_string();
    loop {
        let parent = tspath::get_directory_path(&d);
        let done = parent == d;
        out.push(d);
        if done {
            return out;
        }
        d = parent;
    }
}

fn components(path: &str) -> Vec<String> {
    tspath::get_path_components(path, "")
}

/// TypeScript's parseNodeModuleFromPath (a file, not a folder): the package directory of a path in node_modules.
fn package_directory_of(resolved: &str) -> Option<String> {
    let path = tspath::normalize_path(resolved);
    let idx = path.rfind("/node_modules/")?;
    let after_nm = idx + "/node_modules/".len();
    let next = |prev: usize| {
        path[(prev + 1).min(path.len())..]
            .find('/')
            .map_or(prev, |i| prev + 1 + i)
    };
    let mut after_name = next(after_nm);
    if path.as_bytes().get(after_nm) == Some(&b'@') {
        after_name = next(after_name);
    }
    Some(path[..after_name].to_string())
}

fn mangle_scoped_package_name(name: &str) -> String {
    if name.starts_with('@') && name.contains('/') {
        return name.replacen('/', "__", 1)[1..].to_string();
    }
    name.to_string()
}

fn parse_package_name(name: &str) -> (&str, &str) {
    let mut idx = name.find('/');
    if name.starts_with('@') {
        let from = idx.map_or(0, |i| i + 1);
        idx = name[from..].find('/').map(|i| i + from);
    }
    match idx {
        None => (name, ""),
        Some(i) => (&name[..i], &name[i + 1..]),
    }
}

fn normalize_path_for_cjs_resolution(dir: &str, name: &str) -> (String, Vec<String>) {
    let combined = tspath::combine_paths(dir, &[name]);
    let parts = components(&combined);
    let last = parts.last().map(String::as_str);
    let path = if matches!(last, Some(".") | Some("..")) {
        tspath::ensure_trailing_directory_separator(&tspath::normalize_path(&combined))
    } else {
        tspath::normalize_path(&combined)
    };
    (path, parts)
}

fn compare_options(case_sensitive: bool) -> ComparePathsOptions {
    ComparePathsOptions {
        use_case_sensitive_file_names: case_sensitive,
        current_directory: String::new(),
    }
}

/// A paths table: patterns and exact keys in key order, with their substitutions.
struct PathsTable {
    entries: Vec<(String, Vec<String>)>,
}

enum Matched<'t> {
    Exact(&'t str),
    Pattern {
        key: &'t str,
        prefix: &'t str,
        suffix: &'t str,
    },
}

impl PathsTable {
    fn from_options(o: &CompilerOptions) -> Option<PathsTable> {
        let paths = o.paths.as_ref()?;
        Some(PathsTable {
            entries: paths
                .iter()
                .map(|(k, v)| (k.clone(), v.clone().unwrap_or_default()))
                .collect(),
        })
    }

    fn from_value(v: &Value) -> PathsTable {
        PathsTable {
            entries: own_keys(v)
                .into_iter()
                .map(|k| {
                    let s = substitutions(own(v, &k));
                    (k, s)
                })
                .collect(),
        }
    }

    fn substitutions(&self, key: &str) -> &[String] {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map_or(&[], |(_, s)| s.as_slice())
    }

    /// matchPatternOrExact: an exact key, else the matching pattern with the longest prefix (the first on ties).
    fn matched<'t>(&'t self, candidate: &str) -> Option<Matched<'t>> {
        let mut best: Option<Matched<'t>> = None;
        let mut longest: Option<usize> = None;
        for (key, _) in &self.entries {
            let Some(star) = key.find('*') else {
                if key == candidate {
                    return Some(Matched::Exact(key));
                }
                continue;
            };
            if key[star + 1..].contains('*') {
                continue;
            }
            let (prefix, suffix) = (&key[..star], &key[star + 1..]);
            let matches = candidate.len() >= prefix.len() + suffix.len()
                && candidate.starts_with(prefix)
                && candidate.ends_with(suffix);
            if matches && longest.is_none_or(|l| prefix.len() > l) {
                longest = Some(prefix.len());
                best = Some(Matched::Pattern {
                    key,
                    prefix,
                    suffix,
                });
            }
        }
        best
    }
}

#[derive(Clone)]
enum Loader {
    /// nodeLoadModuleByRelativeName with package.json lookup (Node10 settings and module names).
    NodeRelative,
    /// loadModuleFromFileNoPackageId (Classic).
    Classic,
    /// The loader of a package directory's main/types/typesVersions.
    PackageField,
    /// The loader of a package in a node_modules directory.
    NodeModules(Option<PackageInfo>),
}

/// TypeScript's module resolution state.
struct St<'e> {
    env: &'e Env<'e>,
    o: &'e CompilerOptions,
    features: u8,
    conditions: Vec<String>,
    request_dir: Option<String>,
    from_package_field: bool,
}

/// TypeScript's getConditions for Node10 and Classic.
fn conditions_for(kind: Kind, o: &CompilerOptions, mode: ResolutionMode) -> Vec<String> {
    if mode == ModuleKind::NONE && kind == Kind::Node10 {
        return Vec::new();
    }
    let mut c = vec![
        if mode == ModuleKind::ES_NEXT {
            "import"
        } else {
            "require"
        }
        .to_string(),
    ];
    if !o.no_dts_resolution.is_true() {
        c.push("types".into());
    }
    c.push("node".into());
    c.extend(o.custom_conditions.iter().flatten().cloned());
    c
}

fn resolve_json_module(o: &CompilerOptions) -> bool {
    // the options contract stores TypeScript 5's computed value
    o.resolve_json_module.is_true()
}

fn node10_module(
    env: &Env,
    o: &CompilerOptions,
    name: &str,
    dir: &str,
    mode: ResolutionMode,
) -> Option<(Res, bool)> {
    let extensions = if o.no_dts_resolution.is_true() {
        EXT_TS | EXT_JS | if resolve_json_module(o) { EXT_JSON } else { 0 }
    } else {
        EXT_TS | EXT_JS | EXT_DTS | if resolve_json_module(o) { EXT_JSON } else { 0 }
    };
    let with_mode = mode != ModuleKind::NONE;
    let conditions = if with_mode {
        conditions_for(Kind::Node10, o, mode)
    } else {
        Vec::new()
    };
    let mut st = St {
        env,
        o,
        features: if with_mode { F_ALL } else { 0 },
        conditions,
        request_dir: Some(dir.to_string()),
        from_package_field: false,
    };
    st.node_worker(name, dir, extensions)
}

fn classic_module(env: &Env, o: &CompilerOptions, name: &str, dir: &str) -> Option<(Res, bool)> {
    let mut st = St {
        env,
        o,
        features: 0,
        conditions: Vec::new(),
        request_dir: Some(dir.to_string()),
        from_package_field: false,
    };
    let found = st.classic_try(TYPES, name, dir).or_else(|| {
        st.classic_try(
            EXT_JS | if resolve_json_module(o) { EXT_JSON } else { 0 },
            name,
            dir,
        )
    });
    let found = found.map(|r| {
        let external = path_contains_node_modules(&r.path);
        (r, external)
    });
    st.handle_symlink(name, found)
}

fn type_reference(
    env: &Env,
    o: &CompilerOptions,
    kind: Kind,
    raw: (Tristate, Tristate),
    name: &str,
    containing_file: Option<&str>,
    mode: ResolutionMode,
) -> ResolvedTypeReferenceDirective {
    let type_roots: Vec<String> = match &o.type_roots {
        Some(roots) => roots.clone(),
        None => {
            let base = if o.config_file_path.is_empty() {
                env.cwd.to_string()
            } else {
                tspath::get_directory_path(&o.config_file_path)
            };
            ancestors(&tspath::normalize_path(&base))
                .iter()
                .map(|d| tspath::combine_paths(d, &["node_modules", "@types"]))
                .collect()
        }
    };
    let mut features = 0;
    match raw.0 {
        Tristate::True => features |= F_EXPORTS,
        Tristate::False => features &= !F_EXPORTS,
        Tristate::Unknown => {}
    }
    match raw.1 {
        Tristate::True => features |= F_IMPORTS,
        Tristate::False => features &= !F_IMPORTS,
        Tristate::Unknown => {}
    }
    if mode != ModuleKind::NONE {
        features |= F_ALL;
    }
    let conditions = if features & F_EXPORTS != 0 {
        conditions_for(kind, o, mode)
    } else {
        Vec::new()
    };
    let containing_dir = containing_file.map(tspath::get_directory_path);
    let mut st = St {
        env,
        o,
        features,
        conditions,
        request_dir: containing_dir.clone(),
        from_package_field: false,
    };

    let typescript_only = |r: Option<Res>| r.map(|r| (r.path, r.package_id));
    let mut primary = true;
    let mut found = None;
    for root in &type_roots {
        let candidate = candidate_from_type_root(root, name);
        let exists = env.fs.directory_exists(root);
        if o.type_roots.is_some()
            && let Some(file) = st.load_from_file(EXT_DTS, &candidate, !exists)
        {
            let package = package_directory_of(&file.path).and_then(|d| st.package_info(&d, false));
            found = typescript_only(st.with_package_id(package.as_ref(), Some(file)));
            break;
        }
        if let Some(r) =
            typescript_only(st.load_node_module_from_directory(EXT_DTS, &candidate, !exists, true))
        {
            found = Some(r);
            break;
        }
    }
    if found.is_none() {
        primary = false;
        if let (Some(file), Some(initial)) = (containing_file, containing_dir.as_deref())
            && (o.type_roots.is_none() || !file.ends_with(INFERRED_TYPES_CONTAINING_FILE))
        {
            let r = if !tspath::is_external_module_name_relative(name) {
                st.nearest_node_modules(EXT_DTS, name, initial, false)
            } else {
                let (candidate, _) = normalize_path_for_cjs_resolution(initial, name);
                st.node_load_relative(EXT_DTS, &candidate, false, true)
            };
            found = typescript_only(r);
        }
    }
    let Some((file_name, package_id)) = found else {
        return ResolvedTypeReferenceDirective::default();
    };
    let external = path_contains_node_modules(&file_name);
    let (resolved, original) = if o.preserve_symlinks.is_true() {
        (file_name, None)
    } else {
        st.original_and_resolved(file_name)
    };
    ResolvedTypeReferenceDirective {
        resolution_diagnostics: &[],
        primary,
        resolved_file_name: alloc_str(&resolved),
        original_path: original.as_deref().map_or("", alloc_str),
        package_id: package_id.as_ref().map(to_package_id).unwrap_or_default(),
        is_external_library_import: external,
    }
}

fn candidate_from_type_root(root: &str, name: &str) -> String {
    let name = if root.ends_with("/node_modules/@types") || root.ends_with("/node_modules/@types/")
    {
        mangle_scoped_package_name(name)
    } else {
        name.to_string()
    };
    tspath::combine_paths(root, &[&name])
}

impl St<'_> {
    fn dir_exists(&self, dir: &str) -> bool {
        self.env.fs.directory_exists(dir)
    }

    fn realpath(&self, path: &str) -> String {
        tspath::normalize_path(&self.env.fs.realpath(path))
    }

    /// getOriginalAndResolvedFileName: the real path, unless it differs only in case.
    fn original_and_resolved(&self, file: String) -> (String, Option<String>) {
        let real = self.realpath(&file);
        if tspath::compare_paths(&file, &real, &compare_options(self.env.case_sensitive))
            == std::cmp::Ordering::Equal
        {
            (file, None)
        } else {
            (real, Some(file))
        }
    }

    fn handle_symlink(&self, name: &str, found: Option<(Res, bool)>) -> Option<(Res, bool)> {
        let (mut r, external) = found?;
        if !self.o.preserve_symlinks.is_true()
            && external
            && r.original_path.is_none()
            && !tspath::is_external_module_name_relative(name)
        {
            let (resolved, original) = self.original_and_resolved(std::mem::take(&mut r.path));
            r.path = resolved;
            r.original_path = original;
        }
        Some((r, external))
    }

    // ---- Node10 ----

    fn node_worker(&mut self, name: &str, dir: &str, extensions: u8) -> Option<(Res, bool)> {
        let priority = extensions & TYPES;
        let secondary = extensions & !TYPES;
        let mut found = if priority != 0 {
            self.node_try(priority, name, dir)
        } else {
            None
        };
        if found.is_none() && secondary != 0 {
            found = self.node_try(secondary, name, dir);
        }
        self.handle_symlink(name, found)
    }

    fn node_try(&mut self, extensions: u8, name: &str, dir: &str) -> Option<(Res, bool)> {
        if let Some(r) = self.optional_settings(extensions, name, dir, &Loader::NodeRelative) {
            let external = path_contains_node_modules(&r.path);
            return Some((r, external));
        }
        if !tspath::is_external_module_name_relative(name) {
            if self.features & F_IMPORTS != 0
                && name.starts_with('#')
                && let Some(r) = self.load_from_imports(extensions, name, dir)
            {
                return r.map(|r| (r, false));
            }
            if self.features & F_SELF_NAME != 0
                && let Some(r) = self.load_from_self_name(extensions, name, dir)
            {
                return r.map(|r| (r, false));
            }
            if name.contains(':') {
                return None;
            }
            let mut r = self.nearest_node_modules(extensions, name, dir, false);
            if extensions & EXT_DTS != 0 && r.is_none() {
                r = self.from_type_root(name);
            }
            return r.map(|r| (r, true));
        }
        let (candidate, parts) = normalize_path_for_cjs_resolution(dir, name);
        self.node_load_relative(extensions, &candidate, false, true)
            .map(|r| (r, parts.iter().any(|p| p == "node_modules")))
    }

    // ---- Classic ----

    fn classic_try(&mut self, extensions: u8, name: &str, dir: &str) -> Option<Res> {
        if let Some(r) = self.optional_settings(extensions, name, dir, &Loader::Classic) {
            return Some(r);
        }
        if tspath::is_external_module_name_relative(name) {
            let candidate = tspath::normalize_path(&tspath::combine_paths(dir, &[name]));
            return self.load_from_file(extensions, &candidate, false);
        }
        for ancestor in ancestors(dir) {
            let search = tspath::normalize_path(&tspath::combine_paths(&ancestor, &[name]));
            if let Some(r) = self.load_from_file(extensions, &search, false) {
                return Some(r);
            }
        }
        if extensions & TYPES != 0 {
            let mut r = self.nearest_node_modules(EXT_DTS, name, dir, true);
            if extensions & EXT_DTS != 0 && r.is_none() {
                r = self.from_type_root(name);
            }
            return r;
        }
        None
    }

    // ---- paths, baseUrl, rootDirs ----

    fn optional_settings(
        &mut self,
        extensions: u8,
        name: &str,
        dir: &str,
        loader: &Loader,
    ) -> Option<Res> {
        if !tspath::path_is_relative(name)
            && let Some(table) = PathsTable::from_options(self.o)
        {
            let base = self.paths_base_path();
            if let Some(v) = self.try_paths(extensions, name, &base, &table, loader, false) {
                return v;
            }
        }
        if !tspath::is_external_module_name_relative(name) {
            if self.o.base_url.is_empty() {
                return None;
            }
            let candidate =
                tspath::normalize_path(&tspath::combine_paths(&self.o.base_url, &[name]));
            let only = !self.dir_exists(&tspath::get_directory_path(&candidate));
            return self.run_loader(loader, extensions, &candidate, only);
        }
        self.root_dirs(extensions, name, dir, loader)
    }

    /// getPathsBasePath: baseUrl, else the directory of the config that declares paths, else the current directory.
    fn paths_base_path(&self) -> String {
        if !self.o.base_url.is_empty() {
            return self.o.base_url.clone();
        }
        if !self.o.paths_base_path.is_empty() {
            return self.o.paths_base_path.clone();
        }
        self.env.cwd.to_string()
    }

    fn root_dirs(&mut self, extensions: u8, name: &str, dir: &str, loader: &Loader) -> Option<Res> {
        let root_dirs = self.o.root_dirs.clone()?;
        let candidate = tspath::normalize_path(&tspath::combine_paths(dir, &[name]));
        let mut matched: Option<(&String, String)> = None;
        for root in &root_dirs {
            let mut normalized = tspath::normalize_path(root);
            if !normalized.ends_with('/') {
                normalized.push('/');
            }
            if candidate.starts_with(&normalized)
                && matched
                    .as_ref()
                    .is_none_or(|(_, p)| p.len() < normalized.len())
            {
                matched = Some((root, normalized));
            }
        }
        let (matched_root, prefix) = matched?;
        let suffix = candidate[prefix.len()..].to_string();
        let only = !self.dir_exists(dir);
        if let Some(r) = self.run_loader(loader, extensions, &candidate, only) {
            return Some(r);
        }
        for root in &root_dirs {
            if root == matched_root {
                continue;
            }
            let candidate = tspath::combine_paths(&tspath::normalize_path(root), &[&suffix]);
            let only = !self.dir_exists(&tspath::get_directory_path(&candidate));
            if let Some(r) = self.run_loader(loader, extensions, &candidate, only) {
                return Some(r);
            }
        }
        None
    }

    /// tryLoadModuleUsingPaths: Some(result) when a key matched (a failed match still ends the lookup it belongs to).
    fn try_paths(
        &mut self,
        extensions: u8,
        name: &str,
        base: &str,
        table: &PathsTable,
        loader: &Loader,
        only: bool,
    ) -> Option<Option<Res>> {
        let matched = table.matched(name)?;
        let (key, star) = match matched {
            Matched::Exact(k) => (k, None),
            Matched::Pattern {
                key,
                prefix,
                suffix,
            } => (key, Some(&name[prefix.len()..name.len() - suffix.len()])),
        };
        for subst in table.substitutions(key) {
            let path = match star {
                Some(s) if !s.is_empty() => js_replace_star(subst, s, false),
                _ => subst.clone(),
            };
            let candidate = tspath::normalize_path(&tspath::combine_paths(base, &[&path]));
            if let Some(ext) = extension_from_path(subst)
                && let Some(p) = self.try_file(&candidate, only)
            {
                return Some(Some(res(p, ext, false)));
            }
            let only = only || !self.dir_exists(&tspath::get_directory_path(&candidate));
            if let Some(r) = self.run_loader(loader, extensions, &candidate, only) {
                return Some(Some(r));
            }
        }
        Some(None)
    }

    fn run_loader(
        &mut self,
        loader: &Loader,
        extensions: u8,
        candidate: &str,
        only: bool,
    ) -> Option<Res> {
        match loader {
            Loader::NodeRelative => self.node_load_relative(extensions, candidate, only, true),
            Loader::Classic => self.load_from_file(extensions, candidate, only),
            Loader::PackageField => {
                if let Some(r) =
                    self.load_file_from_package_field(extensions, candidate, None, only)
                {
                    return Some(r);
                }
                let expanded = if extensions == EXT_DTS {
                    TYPES
                } else {
                    extensions
                };
                let saved = self.from_package_field;
                self.from_package_field = true;
                let r = self.node_load_relative(expanded, candidate, only, false);
                self.from_package_field = saved;
                r.map(|mut r| {
                    r.package_id = None;
                    r
                })
            }
            Loader::NodeModules(package) => {
                let r = match self.load_from_file(extensions, candidate, only) {
                    Some(r) => Some(r),
                    None => {
                        self.node_directory_worker(extensions, candidate, only, package.as_ref())
                    }
                };
                self.with_package_id(package.as_ref(), r)
            }
        }
    }

    // ---- files ----

    fn try_file_lookup(&self, file: &str, only: bool) -> Option<String> {
        (!only && self.env.fs.file_exists(file)).then(|| file.to_string())
    }

    fn try_file(&self, file: &str, only: bool) -> Option<String> {
        match self.o.module_suffixes.as_deref() {
            Some(suffixes) if !suffixes.is_empty() => {
                let ext = extension_from_path(file).unwrap_or("");
                let stem = &file[..file.len() - ext.len()];
                suffixes
                    .iter()
                    .find_map(|suffix| self.try_file_lookup(&format!("{stem}{suffix}{ext}"), only))
            }
            _ => self.try_file_lookup(file, only),
        }
    }

    fn try_adding_extensions(
        &self,
        candidate: &str,
        extensions: u8,
        original: &str,
        only: bool,
    ) -> Option<Res> {
        let mut only = only;
        if !only {
            let dir = tspath::get_directory_path(candidate);
            if !dir.is_empty() {
                only = !self.dir_exists(&dir);
            }
        }
        let try_ext = |ext: &str, ts_ext: bool| -> Option<Res> {
            self.try_file(&format!("{candidate}{ext}"), only)
                .map(|p| res(p, ext, !self.from_package_field && ts_ext))
        };
        let has = |e: u8| extensions & e != 0;
        match original {
            ".mjs" | ".mts" | ".d.mts" => {
                let t = original == ".mts" || original == ".d.mts";
                (has(EXT_TS).then(|| try_ext(".mts", t)).flatten())
                    .or_else(|| has(EXT_DTS).then(|| try_ext(".d.mts", t)).flatten())
                    .or_else(|| has(EXT_JS).then(|| try_ext(".mjs", false)).flatten())
            }
            ".cjs" | ".cts" | ".d.cts" => {
                let t = original == ".cts" || original == ".d.cts";
                (has(EXT_TS).then(|| try_ext(".cts", t)).flatten())
                    .or_else(|| has(EXT_DTS).then(|| try_ext(".d.cts", t)).flatten())
                    .or_else(|| has(EXT_JS).then(|| try_ext(".cjs", false)).flatten())
            }
            ".json" => (has(EXT_DTS).then(|| try_ext(".d.json.ts", false)).flatten())
                .or_else(|| has(EXT_JSON).then(|| try_ext(".json", false)).flatten()),
            ".tsx" | ".jsx" => {
                let t = original == ".tsx";
                (has(EXT_TS)
                    .then(|| try_ext(".tsx", t).or_else(|| try_ext(".ts", t)))
                    .flatten())
                .or_else(|| has(EXT_DTS).then(|| try_ext(".d.ts", t)).flatten())
                .or_else(|| {
                    has(EXT_JS)
                        .then(|| try_ext(".jsx", false).or_else(|| try_ext(".js", false)))
                        .flatten()
                })
            }
            ".ts" | ".d.ts" | ".js" | "" => {
                let t = original == ".ts" || original == ".d.ts";
                (has(EXT_TS)
                    .then(|| try_ext(".ts", t).or_else(|| try_ext(".tsx", t)))
                    .flatten())
                .or_else(|| has(EXT_DTS).then(|| try_ext(".d.ts", t)).flatten())
                .or_else(|| {
                    has(EXT_JS)
                        .then(|| try_ext(".js", false).or_else(|| try_ext(".jsx", false)))
                        .flatten()
                })
            }
            _ => {
                if has(EXT_DTS)
                    && !tspath::is_declaration_file_name(&format!("{candidate}{original}"))
                {
                    try_ext(&format!(".d{original}.ts"), false)
                } else {
                    None
                }
            }
        }
    }

    fn load_from_file_no_implicit_extensions(
        &self,
        extensions: u8,
        candidate: &str,
        only: bool,
    ) -> Option<Res> {
        if !tspath::get_base_file_name(candidate).contains('.') {
            return None;
        }
        let mut stem = remove_file_extension(candidate);
        if stem.len() == candidate.len() {
            stem = &candidate[..candidate.rfind('.').unwrap_or(0)];
        }
        self.try_adding_extensions(stem, extensions, &candidate[stem.len()..], only)
    }

    fn load_from_file(&self, extensions: u8, candidate: &str, only: bool) -> Option<Res> {
        self.load_from_file_no_implicit_extensions(extensions, candidate, only)
            .or_else(|| self.try_adding_extensions(candidate, extensions, "", only))
    }

    fn load_file_from_package_field(
        &self,
        extensions: u8,
        candidate: &str,
        package_value: Option<&str>,
        only: bool,
    ) -> Option<Res> {
        let is_one_of = |exts: &[&str]| exts.iter().any(|e| file_extension_is(candidate, e));
        if (extensions & EXT_TS != 0 && is_one_of(TS_IMPLEMENTATION_EXTENSIONS))
            || (extensions & EXT_DTS != 0 && is_one_of(DECLARATION_EXTENSIONS))
        {
            self.try_file(candidate, only)?;
            let ext = TS_EXTENSIONS_FOR_EXTRACT
                .iter()
                .copied()
                .find(|e| file_extension_is(candidate, e))
                .unwrap_or("");
            return Some(res(
                candidate.to_string(),
                ext,
                package_value.is_some_and(|v| !v.ends_with(ext)),
            ));
        }
        self.load_from_file_no_implicit_extensions(extensions, candidate, only)
    }

    fn node_load_relative(
        &mut self,
        extensions: u8,
        candidate: &str,
        only: bool,
        consider_package_json: bool,
    ) -> Option<Res> {
        let mut only = only;
        if !tspath::has_trailing_directory_separator(candidate) {
            if !only && !self.dir_exists(&tspath::get_directory_path(candidate)) {
                only = true;
            }
            if let Some(file) = self.load_from_file(extensions, candidate, only) {
                let package = if consider_package_json {
                    package_directory_of(&file.path).and_then(|d| self.package_info(&d, false))
                } else {
                    None
                };
                return self.with_package_id(package.as_ref(), Some(file));
            }
        }
        if !only && !self.dir_exists(candidate) {
            only = true;
        }
        self.load_node_module_from_directory(extensions, candidate, only, consider_package_json)
    }

    fn load_node_module_from_directory(
        &mut self,
        extensions: u8,
        candidate: &str,
        only: bool,
        consider_package_json: bool,
    ) -> Option<Res> {
        let package = if consider_package_json {
            self.package_info(candidate, only)
        } else {
            None
        };
        let r = self.node_directory_worker(extensions, candidate, only, package.as_ref());
        self.with_package_id(package.as_ref(), r)
    }

    fn node_directory_worker(
        &mut self,
        extensions: u8,
        candidate: &str,
        only: bool,
        package: Option<&PackageInfo>,
    ) -> Option<Res> {
        let version_paths = package.and_then(|p| self.version_paths(p));
        let mut package_file = None;
        if let Some(p) = package
            && tspath::compare_paths(&p.dir, candidate, &compare_options(self.env.case_sensitive))
                == std::cmp::Ordering::Equal
        {
            if extensions & EXT_DTS != 0 {
                package_file = path_field(p, "typings").or_else(|| path_field(p, "types"));
            }
            if package_file.is_none() && extensions & (EXT_TS | EXT_JS | EXT_DTS) != 0 {
                package_file = path_field(p, "main");
            }
        }
        let loader = Loader::PackageField;
        let only_for_package_file = package_file
            .as_ref()
            .map(|f| !self.dir_exists(&tspath::get_directory_path(f)));
        let only_for_index = only || !self.dir_exists(candidate);
        let index_path = tspath::combine_paths(candidate, &["index"]);
        if let Some(paths) = version_paths
            && package_file
                .as_ref()
                .is_none_or(|f| tspath::contains_path(candidate, f, &compare_options(true)))
        {
            let module_name = tspath::get_relative_path_from_directory(
                candidate,
                package_file.as_deref().unwrap_or(&index_path),
                &compare_options(true),
            );
            let table = PathsTable::from_value(&paths);
            if let Some(r) = self.try_paths(
                extensions,
                &module_name,
                candidate,
                &table,
                &loader,
                only_for_package_file.unwrap_or(false) || only_for_index,
            ) {
                return r.map(strip_package_id);
            }
        }
        if let Some(file) = &package_file
            && let Some(r) = self.run_loader(
                &loader,
                extensions,
                file,
                only_for_package_file.unwrap_or(false),
            )
        {
            return Some(strip_package_id(r));
        }
        self.load_from_file(extensions, &index_path, only_for_index)
    }

    fn with_package_id(&self, package: Option<&PackageInfo>, r: Option<Res>) -> Option<Res> {
        let mut r = r?;
        r.package_id = package.and_then(|p| {
            let name = p.string_field("name")?;
            let version = p.string_field("version")?;
            let sub = r.path.get(p.dir.len() + 1..).unwrap_or("").to_string();
            Some(OwnedPackageId {
                name: name.to_string(),
                sub_module_name: sub,
                version: version.to_string(),
                peer_dependencies: self.peer_dependencies(p).unwrap_or_default(),
            })
        });
        Some(r)
    }

    // ---- package.json ----

    fn package_info(&self, dir: &str, only: bool) -> Option<PackageInfo> {
        if only {
            return None;
        }
        let path = tspath::combine_paths(dir, &["package.json"]);
        if let Some(hit) = self.env.packages.lock().unwrap().get(&path) {
            return hit.as_ref().map(|c| PackageInfo {
                dir: dir.to_string(),
                contents: Arc::clone(c),
            });
        }
        let contents = (self.dir_exists(dir) && self.env.fs.file_exists(&path))
            .then(|| Arc::new(read_package_json(self.env.fs, &path)));
        self.env
            .packages
            .lock()
            .unwrap()
            .insert(path, contents.clone());
        contents.map(|contents| PackageInfo {
            dir: dir.to_string(),
            contents,
        })
    }

    fn package_scope(&self, dir: &str) -> Option<PackageInfo> {
        ancestors(dir)
            .iter()
            .find_map(|d| self.package_info(d, false))
    }

    fn version_paths(&self, p: &PackageInfo) -> Option<Value> {
        p.contents
            .version_paths
            .get_or_init(|| {
                let tv = p.field("typesVersions").filter(|v| is_object(v))?;
                for key in own_keys(tv) {
                    let Some(range) = semver::try_parse_version_range(&key) else {
                        continue;
                    };
                    if range.test(ts_version()) {
                        let paths = own(tv, &key)?;
                        return is_object(paths).then(|| paths.clone());
                    }
                }
                None
            })
            .clone()
    }

    fn peer_dependencies(&self, p: &PackageInfo) -> Option<String> {
        p.contents
            .peer_dependencies
            .get_or_init(|| {
                let peers = p.field("peerDependencies").filter(|v| is_object(v))?;
                let real = self.realpath(&p.dir);
                let node_modules = match real.rfind("node_modules") {
                    Some(i) => format!("{}/", &real[..i + "node_modules".len()]),
                    None => format!("{}/", js::slice_utf16(&real, 0, 11)),
                };
                let mut out = String::new();
                for key in own_keys(peers) {
                    if let Some(info) = self.package_info(&format!("{node_modules}{key}"), false) {
                        let version = info
                            .field("version")
                            .map_or_else(|| "undefined".to_string(), js::to_display);
                        out.push_str(&format!("+{key}@{version}"));
                    }
                }
                (!out.is_empty()).then_some(out)
            })
            .clone()
    }

    // ---- node_modules ----

    fn nearest_node_modules(
        &mut self,
        extensions: u8,
        name: &str,
        dir: &str,
        types_scope_only: bool,
    ) -> Option<Res> {
        let priority = extensions & TYPES;
        let secondary = extensions & !TYPES;
        if priority != 0
            && let Some(r) = self.node_modules_lookup(priority, name, dir, types_scope_only)
        {
            return Some(r);
        }
        if secondary != 0 && !types_scope_only {
            return self.node_modules_lookup(secondary, name, dir, false);
        }
        None
    }

    fn node_modules_lookup(
        &mut self,
        extensions: u8,
        name: &str,
        dir: &str,
        types_scope_only: bool,
    ) -> Option<Res> {
        for ancestor in ancestors(&tspath::normalize_slashes(dir)) {
            if tspath::get_base_file_name(&ancestor) == "node_modules" {
                continue;
            }
            if let Some(r) =
                self.immediate_node_modules(extensions, name, &ancestor, types_scope_only)
            {
                return Some(r);
            }
        }
        None
    }

    fn immediate_node_modules(
        &mut self,
        extensions: u8,
        name: &str,
        dir: &str,
        types_scope_only: bool,
    ) -> Option<Res> {
        let node_modules = tspath::combine_paths(dir, &["node_modules"]);
        let exists = self.dir_exists(&node_modules);
        if !types_scope_only
            && let Some(r) = self.specific_node_modules(extensions, name, &node_modules, exists)
        {
            return Some(r);
        }
        if extensions & EXT_DTS != 0 {
            let at_types = tspath::combine_paths(&node_modules, &["@types"]);
            let at_types_exists = exists && self.dir_exists(&at_types);
            return self.specific_node_modules(
                EXT_DTS,
                &mangle_scoped_package_name(name),
                &at_types,
                at_types_exists,
            );
        }
        None
    }

    fn specific_node_modules(
        &mut self,
        extensions: u8,
        name: &str,
        node_modules: &str,
        exists: bool,
    ) -> Option<Res> {
        let candidate = tspath::normalize_path(&tspath::combine_paths(node_modules, &[name]));
        let (package_name, rest) = parse_package_name(name);
        let package_directory = tspath::combine_paths(node_modules, &[package_name]);
        let mut root_package = None;
        let mut package = self.package_info(&candidate, !exists);
        if !rest.is_empty() && package.is_some() {
            let use_file = if self.features & F_EXPORTS == 0 {
                true
            } else {
                root_package = self.package_info(&package_directory, !exists);
                root_package
                    .as_ref()
                    .is_none_or(|p| p.field("exports").is_none())
            };
            if use_file {
                if let Some(file) = self.load_from_file(extensions, &candidate, !exists) {
                    return Some(file);
                }
                let from_directory =
                    self.node_directory_worker(extensions, &candidate, !exists, package.as_ref());
                return self.with_package_id(package.as_ref(), from_directory);
            }
        }
        if !rest.is_empty() {
            package = match root_package {
                Some(p) => Some(p),
                None => self.package_info(&package_directory, !exists),
            };
        }
        if let Some(p) = &package
            && self.features & F_EXPORTS != 0
            && p.field("exports").is_some_and(truthy)
        {
            let subpath = tspath::combine_paths(".", &[rest]);
            return self.load_from_exports(p, extensions, &subpath).flatten();
        }
        let loader = Loader::NodeModules(package.clone());
        if !rest.is_empty()
            && let Some(p) = &package
            && let Some(paths) = self.version_paths(p)
        {
            let package_exists = exists && self.dir_exists(&package_directory);
            let table = PathsTable::from_value(&paths);
            if let Some(r) = self.try_paths(
                extensions,
                rest,
                &package_directory,
                &table,
                &loader,
                !package_exists,
            ) {
                return r;
            }
        }
        self.run_loader(&loader, extensions, &candidate, !exists)
    }

    fn from_type_root(&mut self, name: &str) -> Option<Res> {
        let roots = self.o.type_roots.clone()?;
        for root in &roots {
            let candidate = candidate_from_type_root(root, name);
            let exists = self.dir_exists(root);
            if let Some(file) = self.load_from_file(EXT_DTS, &candidate, !exists) {
                let package =
                    package_directory_of(&file.path).and_then(|d| self.package_info(&d, false));
                return self.with_package_id(package.as_ref(), Some(file));
            }
            if let Some(r) =
                self.load_node_module_from_directory(EXT_DTS, &candidate, !exists, true)
            {
                return Some(r);
            }
        }
        None
    }

    // ---- exports, imports, self name ----
    // These lookups return TypeScript's SearchResult: None continues the search, Some(None) ends it unresolved.

    fn load_from_self_name(
        &mut self,
        extensions: u8,
        name: &str,
        dir: &str,
    ) -> Option<Option<Res>> {
        let directory_path = tspath::get_normalized_absolute_path(dir, self.env.cwd);
        let scope = self.package_scope(&directory_path)?;
        if !scope.field("exports").is_some_and(truthy) {
            return None;
        }
        let package_name = scope.string_field("name")?.to_string();
        let parts = components(name);
        let name_parts = components(&package_name);
        if !name_parts
            .iter()
            .enumerate()
            .all(|(i, p)| parts.get(i) == Some(p))
        {
            return None;
        }
        let trailing = &parts[name_parts.len().min(parts.len())..];
        let subpath = if trailing.is_empty() {
            ".".to_string()
        } else {
            format!("./{}", trailing.join("/"))
        };
        let allow_js = match self.o.allow_js {
            Tristate::Unknown => self.o.check_js.is_true(),
            v => v.is_true(),
        };
        if allow_js && !path_contains_node_modules(dir) {
            return self.load_from_exports(&scope, extensions, &subpath);
        }
        let priority = extensions & TYPES;
        let secondary = extensions & !TYPES;
        self.load_from_exports(&scope, priority, &subpath)
            .or_else(|| self.load_from_exports(&scope, secondary, &subpath))
    }

    fn load_from_exports(
        &mut self,
        scope: &PackageInfo,
        extensions: u8,
        subpath: &str,
    ) -> Option<Option<Res>> {
        let exports = scope.field("exports").filter(|v| truthy(v))?.clone();
        if subpath == "." {
            let main = match &exports {
                Value::String(_) | Value::Array(_) => Some(exports.clone()),
                Value::Object(_) if own_keys(&exports).iter().all(|k| !k.starts_with('.')) => {
                    Some(exports.clone())
                }
                _ => own(&exports, ".").cloned(),
            };
            if let Some(main) = main.filter(truthy) {
                return self.load_target(extensions, scope, false, &main, "", false);
            }
        } else if own_keys(&exports).iter().all(|k| k.starts_with('.')) {
            if !is_object(&exports) {
                return Some(None);
            }
            if let Some(r) =
                self.load_from_exports_or_imports(extensions, subpath, &exports, scope, false)
            {
                return Some(r);
            }
        }
        Some(None)
    }

    fn load_from_imports(&mut self, extensions: u8, name: &str, dir: &str) -> Option<Option<Res>> {
        if name == "#" || name.starts_with("#/") {
            return Some(None);
        }
        let directory_path = tspath::get_normalized_absolute_path(dir, self.env.cwd);
        let Some(scope) = self.package_scope(&directory_path) else {
            return Some(None);
        };
        let Some(imports) = scope.field("imports").filter(|v| truthy(v)).cloned() else {
            return Some(None);
        };
        Some(
            self.load_from_exports_or_imports(extensions, name, &imports, &scope, true)
                .flatten(),
        )
    }

    fn load_from_exports_or_imports(
        &mut self,
        extensions: u8,
        name: &str,
        table: &Value,
        scope: &PackageInfo,
        is_imports: bool,
    ) -> Option<Option<Res>> {
        if !name.ends_with('/')
            && !name.contains('*')
            && let Some(target) = own(table, name)
        {
            let target = target.clone();
            return self.load_target(extensions, scope, is_imports, &target, "", false);
        }
        let mut keys: Vec<String> = own_keys(table)
            .into_iter()
            .filter(|k| has_one_asterisk(k) || k.ends_with('/'))
            .collect();
        keys.sort_by(|a, b| tsrs_module::compare_pattern_keys(a, b));
        for key in keys {
            let target = own(table, &key).cloned().unwrap_or(Value::Null);
            if self.features & F_TRAILERS != 0 && matches_pattern_with_trailer(&key, name) {
                let star = key.find('*').unwrap_or(0);
                let (mut start, mut end) = (star, name.len() - (key.len() - 1 - star));
                if end < start {
                    std::mem::swap(&mut start, &mut end);
                }
                let subpath = name[start..end].to_string();
                return self.load_target(extensions, scope, is_imports, &target, &subpath, true);
            } else if key.ends_with('*') && name.starts_with(&key[..key.len() - 1]) {
                let subpath = name[key.len() - 1..].to_string();
                return self.load_target(extensions, scope, is_imports, &target, &subpath, true);
            } else if name.starts_with(&key) {
                let subpath = name[key.len()..].to_string();
                return self.load_target(extensions, scope, is_imports, &target, &subpath, false);
            }
        }
        None
    }

    fn load_target(
        &mut self,
        extensions: u8,
        scope: &PackageInfo,
        is_imports: bool,
        target: &Value,
        subpath: &str,
        pattern: bool,
    ) -> Option<Option<Res>> {
        match target {
            Value::String(t) => {
                Some(self.load_string_target(extensions, scope, is_imports, t, subpath, pattern))
            }
            Value::Object(o) => {
                for condition in o.keys() {
                    if condition == "default"
                        || self.conditions.contains(&condition)
                        || self.applicable_versioned_types_key(&condition)
                    {
                        let sub = o.get(&condition).cloned().unwrap_or(Value::Null);
                        if let Some(r) =
                            self.load_target(extensions, scope, is_imports, &sub, subpath, pattern)
                        {
                            return Some(r);
                        }
                    }
                }
                None
            }
            Value::Array(items) => {
                for item in items {
                    if let Some(r) =
                        self.load_target(extensions, scope, is_imports, item, subpath, pattern)
                    {
                        return Some(r);
                    }
                }
                Some(None)
            }
            _ => Some(None),
        }
    }

    fn applicable_versioned_types_key(&self, key: &str) -> bool {
        self.conditions.iter().any(|c| c == "types")
            && key
                .strip_prefix("types@")
                .and_then(semver::try_parse_version_range)
                .is_some_and(|r| r.test(ts_version()))
    }

    fn load_string_target(
        &mut self,
        extensions: u8,
        scope: &PackageInfo,
        is_imports: bool,
        target: &str,
        subpath: &str,
        pattern: bool,
    ) -> Option<Res> {
        if !pattern && !subpath.is_empty() && !target.ends_with('/') {
            return None;
        }
        if !target.starts_with("./") {
            if is_imports
                && !target.starts_with("../")
                && !target.starts_with('/')
                && !tspath::is_rooted_disk_path(target)
            {
                let lookup = if pattern {
                    js_replace_star(target, subpath, true)
                } else {
                    format!("{target}{subpath}")
                };
                let dir = format!("{}/", scope.dir);
                let mut nested = St {
                    env: self.env,
                    o: self.o,
                    features: self.features,
                    conditions: self.conditions.clone(),
                    request_dir: Some(dir.clone()),
                    from_package_field: false,
                };
                return nested
                    .node_worker(&lookup, &dir, extensions)
                    .map(|(r, _)| r);
            }
            return None;
        }
        let parts = if tspath::path_is_relative(target) {
            components(target)[1..].to_vec()
        } else {
            components(target)
        };
        if parts
            .iter()
            .skip(1)
            .any(|p| p == ".." || p == "." || p == "node_modules")
        {
            return None;
        }
        let resolved_target = tspath::combine_paths(&scope.dir, &[target]);
        if components(subpath)
            .iter()
            .any(|p| p == ".." || p == "." || p == "node_modules")
        {
            return None;
        }
        let joined = if pattern {
            js_replace_star(&resolved_target, subpath, true)
        } else {
            format!("{resolved_target}{subpath}")
        };
        let final_path = tspath::get_normalized_absolute_path(&joined, self.env.cwd);
        if let Some(r) = self.input_file_for_path(extensions, scope, &final_path) {
            return Some(r);
        }
        let r = self.load_file_from_package_field(extensions, &final_path, Some(target), false);
        self.with_package_id(Some(scope), r)
    }

    /// tryLoadInputFileForPath: a source file of the program for an export or import pointing into its outDir.
    fn input_file_for_path(
        &mut self,
        extensions: u8,
        scope: &PackageInfo,
        final_path: &str,
    ) -> Option<Res> {
        if (self.o.declaration_dir.is_empty() && self.o.out_dir.is_empty())
            || final_path.contains("/node_modules/")
        {
            return None;
        }
        let cwd = self.env.cwd;
        let abs = |p: &str| tspath::get_normalized_absolute_path(p, cwd);
        let canonical = |c: &str| {
            if self.env.case_sensitive {
                c.to_string()
            } else {
                tspath::to_file_name_lower_case(c)
            }
        };
        let package_path = tspath::combine_paths(&scope.dir, &["package.json"]);
        let mut guesses = Vec::new();
        if !self.o.root_dir.is_empty()
            || (self.o.composite.is_true() && !self.o.config_file_path.is_empty())
        {
            guesses.push(abs(&common_source_directory(self.o, &[], cwd, &canonical)));
        } else if let Some(request_dir) = &self.request_dir {
            let requesting = abs(&tspath::combine_paths(request_dir, &["index.ts"]));
            let common = abs(&common_source_directory(
                self.o,
                &[requesting, abs(&package_path)],
                cwd,
                &canonical,
            ));
            guesses.push(common.clone());
            let mut fragment = tspath::ensure_trailing_directory_separator(&common);
            while fragment.len() > 1 {
                let mut parts = components(&fragment);
                parts.pop();
                let parent = tspath::get_path_from_path_components(&parts);
                guesses.insert(0, parent.clone());
                fragment = tspath::ensure_trailing_directory_separator(&parent);
            }
        }
        for guess in &guesses {
            let mut candidate_dirs = Vec::new();
            if !self.o.declaration_dir.is_empty() {
                candidate_dirs.push(abs(&tspath::ensure_trailing_directory_separator(
                    &tspath::combine_paths(guess, &[&self.o.declaration_dir]),
                )));
            }
            if !self.o.out_dir.is_empty() && self.o.out_dir != self.o.declaration_dir {
                candidate_dirs.push(abs(&tspath::ensure_trailing_directory_separator(
                    &tspath::combine_paths(guess, &[&self.o.out_dir]),
                )));
            }
            for dir in &candidate_dirs {
                if !tspath::contains_path(
                    dir,
                    final_path,
                    &compare_options(self.env.case_sensitive),
                ) {
                    continue;
                }
                let fragment = final_path.get(dir.len() + 1..).unwrap_or("");
                let input_base = tspath::combine_paths(guess, &[fragment]);
                for ext in [".mjs", ".cjs", ".js", ".json", ".d.mts", ".d.cts", ".d.ts"] {
                    if !file_extension_is(&input_base, ext) {
                        continue;
                    }
                    for input_ext in possible_original_input_extensions(&input_base) {
                        if !extension_is_ok(extensions, input_ext) {
                            continue;
                        }
                        let input = tspath::change_any_extension(
                            &input_base,
                            input_ext,
                            &[ext],
                            !self.env.case_sensitive,
                        );
                        if self.env.fs.file_exists(&input) {
                            let r =
                                self.load_file_from_package_field(extensions, &input, None, false);
                            return self.with_package_id(Some(scope), r);
                        }
                    }
                }
            }
        }
        None
    }
}

fn strip_package_id(mut r: Res) -> Res {
    r.package_id = None;
    r
}

fn path_field(p: &PackageInfo, name: &str) -> Option<String> {
    let value = p.string_field(name).filter(|v| !v.is_empty())?;
    Some(tspath::normalize_path(&tspath::combine_paths(
        &p.dir,
        &[value],
    )))
}

fn has_one_asterisk(key: &str) -> bool {
    key.find('*').is_some_and(|i| key.rfind('*') == Some(i))
}

fn matches_pattern_with_trailer(target: &str, name: &str) -> bool {
    if target.ends_with('*') {
        return false;
    }
    let Some(star) = target.find('*') else {
        return false;
    };
    name.starts_with(&target[..star]) && name.ends_with(&target[star + 1..])
}

fn possible_original_input_extensions(path: &str) -> &'static [&'static str] {
    let is = |exts: &[&str]| exts.iter().any(|e| file_extension_is(path, e));
    if is(&[".d.mts", ".mjs", ".mts"]) {
        &[".mts", ".mjs"]
    } else if is(&[".d.cts", ".cjs", ".cts"]) {
        &[".cts", ".cjs"]
    } else if is(&[".d.json.ts"]) {
        &[".json"]
    } else {
        &[".tsx", ".ts", ".jsx", ".js"]
    }
}

/// getCommonSourceDirectory without a program: rootDir, the composite config's directory, or the files' common
/// directory; with a trailing separator.
fn common_source_directory(
    o: &CompilerOptions,
    files: &[String],
    cwd: &str,
    canonical: &dyn Fn(&str) -> String,
) -> String {
    let mut dir = if !o.root_dir.is_empty() {
        tspath::get_normalized_absolute_path(&o.root_dir, cwd)
    } else if o.composite.is_true() && !o.config_file_path.is_empty() {
        tspath::get_directory_path(&tspath::normalize_slashes(&o.config_file_path))
    } else {
        common_directory_of_files(files, cwd, canonical)
    };
    if !dir.is_empty() && !dir.ends_with('/') {
        dir.push('/');
    }
    dir
}

fn common_directory_of_files(
    files: &[String],
    cwd: &str,
    canonical: &dyn Fn(&str) -> String,
) -> String {
    let mut common: Option<Vec<String>> = None;
    for file in files {
        let mut parts = tspath::get_normalized_path_components(file, cwd);
        parts.pop();
        let Some(c) = &mut common else {
            common = Some(parts);
            continue;
        };
        let n = c.len().min(parts.len());
        for i in 0..n {
            if canonical(&c[i]) != canonical(&parts[i]) {
                if i == 0 {
                    return String::new();
                }
                c.truncate(i);
                break;
            }
        }
        if parts.len() < c.len() {
            c.truncate(parts.len());
        }
    }
    match common {
        Some(c) => tspath::get_path_from_path_components(&c),
        None => cwd.to_string(),
    }
}

fn read_package_json(fs: &dyn FS, path: &str) -> PackageJson {
    let text = fs.read_file(path).unwrap_or_default();
    let content = if text.is_empty() {
        Value::Object(js::Object::new())
    } else {
        let parsed = js::parse_json(&text).ok().or_else(|| {
            let (value, errors) = tsrs_tsoptions::parse_config_file_text_to_json(
                path,
                tspath::Path::new(path),
                &text,
            );
            errors.is_empty().then(|| from_options_value(&value))
        });
        parsed
            .filter(truthy)
            .unwrap_or_else(|| Value::Object(js::Object::new()))
    };
    PackageJson {
        content,
        version_paths: OnceLock::new(),
        peer_dependencies: OnceLock::new(),
    }
}

fn from_options_value(v: &tsrs_tsoptions::CompilerOptionsValue) -> Value {
    use tsrs_tsoptions::CompilerOptionsValue as C;
    match v {
        C::Null => Value::Null,
        C::Bool(b) => Value::Bool(*b),
        C::Float(f) => Value::Number(*f),
        C::Int(i) => Value::Number(*i as f64),
        C::String(s) => Value::String(s.clone()),
        C::Array(a) => Value::Array(a.iter().map(from_options_value).collect()),
        C::NilArray => Value::Array(Vec::new()),
        C::StringArray(a) => Value::Array(a.iter().map(|s| Value::String(s.clone())).collect()),
        C::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), from_options_value(v)))
                .collect(),
        ),
        C::EmptyStruct => Value::Object(js::Object::new()),
        _ => Value::Null,
    }
}
