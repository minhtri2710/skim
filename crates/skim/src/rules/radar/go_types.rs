//! Whether a value of a Go type can bring an option into a function: types are followed through the declarations of the
//! project's packages, by the package each file's imports name. A type from outside the project is not read: one of the
//! standard library cannot hold a project's or a third party's type, and Go's ban on import cycles says that a package
//! the option type's own package imports cannot name the option type. Type arguments are always looked at.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use crate::lang::tree::{self, Node};
use crate::slice::go_args::{PREDECLARED, Reach};
use crate::slice::source::SourceView;

/// An import of a file: the name written before it, and its path; None for a path with an escape that is not read.
pub(super) struct Import {
    pub alias: Option<String>,
    pub path: Option<String>,
}

/// The imports of a Go file, their paths decoded from either quoting.
pub(super) fn imports(root: Node) -> Vec<Import> {
    root.descendants_of_type(&["import_spec"])
        .into_iter()
        .map(|i| Import {
            alias: i.field("name").map(|n| n.text()),
            path: i.field("path").and_then(|p| decoded(&p.text())),
        })
        .collect()
}

fn decoded(literal: &str) -> Option<String> {
    if let Some(raw) = literal.strip_prefix('\u{60}') {
        return raw.strip_suffix('\u{60}').map(str::to_string);
    }
    let inner = literal.strip_prefix('"')?.strip_suffix('"')?;
    let mut out: Vec<u8> = Vec::new();
    let mut rest = inner;
    while let Some(i) = rest.find('\\') {
        out.extend(&rest.as_bytes()[..i]);
        let kind = rest[i + 1..].chars().next()?;
        let (digits, radix, skip) = match kind {
            'x' => (2, 16, 2),
            'u' => (4, 16, 2),
            'U' => (8, 16, 2),
            '0'..='7' => (3, 8, 1),
            _ => return None,
        };
        let from = i + skip;
        let n = u32::from_str_radix(rest.get(from..from + digits)?, radix).ok()?;
        if matches!(kind, 'u' | 'U') {
            out.extend(char::from_u32(n)?.to_string().as_bytes());
        } else {
            out.push(u8::try_from(n).ok()?);
        }
        rest = &rest[from + digits..];
    }
    out.extend(rest.as_bytes());
    String::from_utf8(out).ok()
}

/// The first path elements of the standard library. A path without a dot may be a module's too, so the project's
/// modules, and those its go.mod files or vendor directories name, are looked for first.
const STANDARD: &[&str] = &[
    "archive",
    "arena",
    "bufio",
    "bytes",
    "cmp",
    "compress",
    "container",
    "context",
    "crypto",
    "database",
    "debug",
    "embed",
    "encoding",
    "errors",
    "expvar",
    "flag",
    "fmt",
    "go",
    "hash",
    "html",
    "image",
    "index",
    "io",
    "iter",
    "log",
    "maps",
    "math",
    "mime",
    "net",
    "os",
    "path",
    "plugin",
    "reflect",
    "regexp",
    "runtime",
    "slices",
    "sort",
    "strconv",
    "strings",
    "structs",
    "sync",
    "syscall",
    "testing",
    "text",
    "time",
    "unicode",
    "unique",
    "unsafe",
    "weak",
];

/// A type as written.
#[derive(Clone, Debug)]
enum Ty {
    Named {
        package: Option<String>,
        name: String,
        args: Vec<Ty>,
    },
    /// Pointers, slices and arrays, and a type parameter's constraint.
    Through(Vec<Ty>),
    /// What a map, channel or struct holds.
    Holds(Vec<Ty>),
    /// A func type: its parameter and result types without packages, and the types it names.
    Func {
        shape: String,
        names: Vec<Ty>,
    },
    /// Whether it lists methods, and the types it embeds.
    Interface {
        methods: bool,
        elements: Vec<Ty>,
    },
    Unread,
}

fn parts(n: Node) -> Vec<Node> {
    let mut v = crate::lang::scope::named(Some(n));
    v.retain(|c| !c.kind().contains("comment"));
    v
}

fn read(n: Node) -> Ty {
    let all = |v: Vec<Node>| v.into_iter().map(read).collect::<Vec<_>>();
    let field = |f: &str| n.field(f).map_or(Ty::Unread, read);
    match n.kind() {
        "pointer_type" | "parenthesized_type" | "negated_type" | "type_elem"
        | "type_constraint" => Ty::Through(all(parts(n))),
        "slice_type" | "array_type" => Ty::Through(vec![field("element")]),
        "map_type" => Ty::Holds(vec![field("key"), field("value")]),
        "channel_type" => Ty::Holds(vec![field("value")]),
        "struct_type" => Ty::Holds(
            parts(n)
                .into_iter()
                .flat_map(parts)
                .map(|f| f.field("type").map_or(Ty::Unread, read))
                .collect(),
        ),
        "interface_type" => {
            let (elements, methods): (Vec<Node>, Vec<Node>) =
                parts(n).into_iter().partition(|c| c.kind() == "type_elem");
            Ty::Interface {
                methods: !methods.is_empty(),
                elements: all(elements),
            }
        }
        "function_type" => {
            let mut shape = String::new();
            let mut names = Vec::new();
            for f in ["parameters", "result"] {
                shape.push('(');
                let Some(list) = n.field(f) else { continue };
                let types = if list.kind() == "parameter_list" {
                    parts(list)
                } else {
                    vec![list]
                };
                for p in types {
                    let count = p.fields("name").len().max(1);
                    let t = p.field("type").filter(|_| list.kind() == "parameter_list");
                    let t = t.unwrap_or(p);
                    let text = skim_core::re!(r"\w+\.|\s+", "g").replace_all(&t.text(), "");
                    let dots = if p.kind().starts_with("variadic") {
                        "..."
                    } else {
                        ""
                    };
                    shape += &format!("{dots}{text},").repeat(count);
                    names.push(read(t));
                }
            }
            Ty::Func { shape, names }
        }
        "generic_type" => {
            let args = n.field("type_arguments").map(parts).unwrap_or_default();
            match n.field("type").map(read) {
                Some(Ty::Named { package, name, .. }) => Ty::Named {
                    package,
                    name,
                    args: all(args),
                },
                _ => Ty::Unread,
            }
        }
        "qualified_type" => match (n.field("package"), n.field("name")) {
            (Some(p), Some(t)) => Ty::Named {
                package: Some(p.text()),
                name: t.text(),
                args: vec![],
            },
            _ => Ty::Unread,
        },
        "type_identifier" | "identifier" => Ty::Named {
            package: None,
            name: n.text(),
            args: vec![],
        },
        _ => Ty::Unread,
    }
}

struct Declared {
    file: usize,
    ty: Ty,
    alias: bool,
    /// Its type parameters: what they hold is looked at where they are given.
    params: Vec<String>,
}

struct File {
    path: String,
    imports: Vec<Import>,
}

/// The non-test files of a directory that share a package clause.
struct Package {
    dir: String,
    name: String,
    files: Vec<File>,
    types: HashMap<String, Vec<Declared>>,
}

/// Where a package is.
#[derive(Clone, Debug, PartialEq)]
enum Place {
    Project(String),
    Standard,
    Outside(String),
    Unknown,
}

/// The names in scope that stand for a type parameter.
enum Params<'a> {
    /// A function's, with their constraints (None for a generic receiver's).
    Function(&'a HashMap<String, Option<Ty>>),
    Type(&'a [String]),
}

/// Where a type is written.
struct At<'a> {
    package: &'a Rc<Package>,
    file: usize,
    params: Params<'a>,
}

/// What is known of the option type a function gives.
#[derive(Default)]
struct Target {
    /// The type and its aliases, by place and name.
    names: Vec<(Place, String)>,
    /// The packages of which one must be imported to name the type.
    homes: BTreeSet<String>,
    /// The parameters and result of a func type; unnamed when the function gives the func type itself.
    shape: Option<String>,
    unnamed: bool,
    /// Its declaration was not found.
    unknown: bool,
}

struct Module {
    path: String,
    /// None when it is outside the project.
    dir: Option<String>,
    /// The directory of the go.mod that says so.
    said_in: String,
}

pub(super) struct GoTypes {
    /// The indexed non-test Go files by directory (with a trailing slash; "" at the root).
    dirs: HashMap<String, Vec<String>>,
    modules: Vec<Module>,
    packages: RefCell<HashMap<String, Option<Rc<Package>>>>,
}

fn dir_of(file: &str) -> &str {
    file.rfind('/').map_or("", |i| &file[..=i])
}

fn under<'p>(path: &'p str, module: &str) -> Option<&'p str> {
    let rest = path.strip_prefix(module)?;
    (rest.is_empty() || rest.starts_with('/')).then(|| rest.trim_start_matches('/'))
}

impl GoTypes {
    pub(super) fn new(source: &SourceView, files: &[skim_core::model::FileFact]) -> GoTypes {
        let mut dirs: HashMap<String, Vec<String>> = HashMap::new();
        for f in files {
            let name = &f.path[dir_of(&f.path).len()..];
            if f.language == "go" && !name.ends_with("_test.go") && !name.starts_with(['_', '.']) {
                dirs.entry(dir_of(&f.path).to_string())
                    .or_default()
                    .push(f.path.clone());
            }
        }
        let mut above: BTreeSet<String> = BTreeSet::new();
        for d in dirs.keys() {
            let mut at = d.as_str();
            while above.insert(at.to_string()) && !at.is_empty() {
                at = dir_of(&at[..at.len() - 1]);
            }
        }
        let mut modules = Vec::new();
        for dir in above {
            let text = source
                .workspace
                .abs_path(&format!("{dir}go.mod"))
                .ok()
                .and_then(|p| std::fs::read_to_string(p).ok());
            if let Some(text) = text {
                go_mod(&text, &dir, &mut modules);
            }
        }
        GoTypes {
            dirs,
            modules,
            packages: RefCell::default(),
        }
    }

    /// The package of a directory: its files that share the clause of the first that is not main.
    fn package(&self, source: &SourceView, dir: &str) -> Option<Rc<Package>> {
        if let Some(kept) = self.packages.borrow().get(dir) {
            return kept.clone();
        }
        let mut read_files = Vec::new();
        for path in self.dirs.get(dir).into_iter().flatten() {
            let Ok(text) = source.indexed(path) else {
                continue;
            };
            // a file no build includes says nothing about the package
            if skim_core::re!(r"^//go:build\s+ignore\s*$", "m").test(&text.text) {
                continue;
            }
            let Ok(t) = tree::parse("go", &text.text) else {
                continue;
            };
            let clause = t
                .root()
                .descendants_of_type(&["package_clause"])
                .first()
                .and_then(|c| parts(*c).first().map(|n| n.text()));
            if let Some(clause) = clause {
                read_files.push((path, clause, t));
            }
        }
        let name = read_files
            .iter()
            .map(|(_, c, _)| c)
            .find(|c| *c != "main")
            .or(read_files.first().map(|(_, c, _)| c))
            .cloned();
        let found = name.map(|name| {
            let mut p = Package {
                dir: dir.to_string(),
                name,
                files: vec![],
                types: HashMap::new(),
            };
            for (path, clause, t) in &read_files {
                if *clause != p.name {
                    continue;
                }
                let root = t.root();
                let file = p.files.len();
                p.files.push(File {
                    path: path.to_string(),
                    imports: imports(root),
                });
                for d in parts(root)
                    .into_iter()
                    .filter(|d| d.kind() == "type_declaration")
                    .flat_map(parts)
                {
                    let (Some(n), Some(ty)) = (d.field("name"), d.field("type")) else {
                        continue;
                    };
                    p.types.entry(n.text()).or_default().push(Declared {
                        file,
                        ty: if d.has_error() { Ty::Unread } else { read(ty) },
                        alias: d.kind() == "type_alias",
                        params: d
                            .field("type_parameters")
                            .into_iter()
                            .flat_map(parts)
                            .flat_map(|p| p.fields("name"))
                            .map(|n| n.text())
                            .collect(),
                    });
                }
            }
            Rc::new(p)
        });
        self.packages
            .borrow_mut()
            .insert(dir.to_string(), found.clone());
        found
    }

    /// Where the package of an import path is, seen from a directory.
    fn place(&self, source: &SourceView, path: &str, from: &str) -> Place {
        let home = self
            .modules
            .iter()
            .filter(|m| m.dir.as_deref() == Some(&m.said_in) && from.starts_with(&m.said_in))
            .map(|m| m.said_in.as_str())
            .max_by_key(|d| d.len());
        let named: Vec<(&Module, &str)> = self
            .modules
            .iter()
            .filter_map(|m| Some((m, under(path, &m.path)?)))
            .collect();
        let longest = named.iter().map(|(m, _)| m.path.len()).max();
        let mut best: Vec<(&Module, &str)> = named
            .into_iter()
            .filter(|(m, _)| Some(m.path.len()) == longest)
            .collect();
        if best.iter().any(|(m, _)| m.dir.is_some()) {
            best.retain(|(m, _)| m.dir.is_some());
        }
        // two modules of one path: the one the file's own go.mod means
        if best.iter().any(|(m, _)| m.dir != best[0].0.dir) {
            best.retain(|(m, _)| Some(m.said_in.as_str()) == home);
            if best.is_empty() {
                return Place::Unknown;
            }
        }
        if let Some((m, rest)) = best.first() {
            if let Some(d) = &m.dir {
                let dir = if rest.is_empty() {
                    d.clone()
                } else {
                    format!("{d}{rest}/")
                };
                if self.dirs.contains_key(&dir) {
                    return Place::Project(dir);
                }
            }
            return Place::Outside(path.to_string());
        }
        let first = path.split('/').next().unwrap_or(path);
        let vendored = |d: &str| {
            source
                .workspace
                .abs_path(&format!("{d}vendor/{path}"))
                .is_ok_and(|p| std::path::Path::new(&p).is_dir())
        };
        if STANDARD.contains(&first) && !vendored("") && !home.is_some_and(vendored) {
            Place::Standard
        } else {
            Place::Outside(path.to_string())
        }
    }

    /// The packages a name before a dot may mean in a file. An import without a name of its own goes by its package
    /// clause, which is not read outside the project: then it may be any of those.
    fn named(&self, source: &SourceView, at: &At, alias: &str) -> Vec<Place> {
        let file = &at.package.files[at.file];
        let place = |i: &Import| {
            i.path.as_deref().map_or(Place::Unknown, |p| {
                self.place(source, p, dir_of(&file.path))
            })
        };
        if let Some(i) = file
            .imports
            .iter()
            .find(|i| i.alias.as_deref() == Some(alias))
        {
            return vec![place(i)];
        }
        let mut may = Vec::new();
        for i in file.imports.iter().filter(|i| i.alias.is_none()) {
            let p = place(i);
            let name = match &p {
                Place::Project(dir) => self.package(source, dir).map(|p| p.name.clone()),
                // math/rand/v2 is rand
                Place::Standard => i.path.as_deref().and_then(|p| {
                    p.rsplit('/')
                        .find(|e| !skim_core::re!(r"^v\d+$").test(e))
                        .map(str::to_string)
                }),
                _ => None,
            };
            match name {
                Some(n) if n == alias => return vec![p],
                Some(_) => {}
                None => may.push(p),
            }
        }
        if may.is_empty() {
            may.push(Place::Unknown);
        }
        may
    }

    /// The packages an unqualified type name may come from; None for a predeclared type.
    fn unqualified(&self, source: &SourceView, at: &At, name: &str) -> Option<Vec<Place>> {
        if at.package.types.contains_key(name) {
            return Some(vec![Place::Project(at.package.dir.clone())]);
        }
        if PREDECLARED.contains(&name) {
            return None;
        }
        let dots = self.named(source, at, ".");
        Some(dots)
    }

    fn places(
        &self,
        source: &SourceView,
        at: &At,
        package: Option<&str>,
        name: &str,
    ) -> Vec<Place> {
        match package {
            Some(p) => self.named(source, at, p),
            None => self.unqualified(source, at, name).unwrap_or_default(),
        }
    }

    fn target(&self, source: &SourceView, result: &Ty, at: &At) -> Target {
        let mut out = Target::default();
        self.target_of(source, result, at, true, &mut out);
        out
    }

    fn target_of(&self, source: &SourceView, t: &Ty, at: &At, unnamed: bool, out: &mut Target) {
        match t {
            Ty::Through(v) => {
                for t in v {
                    self.target_of(source, t, at, unnamed, out);
                }
            }
            Ty::Func { shape, names } => {
                out.shape = Some(shape.clone());
                if unnamed {
                    out.unnamed = true;
                    for t in names {
                        self.homes(source, t, at, &mut out.homes);
                    }
                }
            }
            Ty::Named { package, name, .. } => {
                for place in self.places(source, at, package.as_deref(), name) {
                    let key = (place.clone(), name.clone());
                    if out.names.contains(&key) {
                        continue;
                    }
                    out.names.push(key);
                    let Place::Project(dir) = &place else {
                        out.unknown |= place == Place::Unknown;
                        continue;
                    };
                    let p = self.package(source, dir);
                    let declared = p.as_ref().and_then(|p| p.types.get(name));
                    let (Some(p), Some(declared)) = (&p, declared) else {
                        out.unknown = true;
                        continue;
                    };
                    for d in declared {
                        let at = At {
                            package: p,
                            file: d.file,
                            params: Params::Type(&d.params),
                        };
                        if d.alias {
                            self.target_of(source, &d.ty, &at, true, out);
                        } else {
                            out.homes.insert(dir.clone());
                            if matches!(d.ty, Ty::Func { .. }) {
                                self.target_of(source, &d.ty, &at, false, out);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// The project packages that declare the types a func type names.
    fn homes(&self, source: &SourceView, t: &Ty, at: &At, out: &mut BTreeSet<String>) {
        match t {
            Ty::Through(v) | Ty::Holds(v) => {
                for t in v {
                    self.homes(source, t, at, out);
                }
            }
            Ty::Named { package, name, .. } => {
                if let [Place::Project(dir)] =
                    self.places(source, at, package.as_deref(), name).as_slice()
                    && let Some(p) = self.package(source, dir)
                    && p.types
                        .get(name)
                        .is_some_and(|d| d.iter().all(|d| !d.alias))
                {
                    out.insert(dir.clone());
                }
            }
            _ => {}
        }
    }

    /// Whether a value of the type may hold the target; inside is false for the type of a parameter itself and what it
    /// points to or lists.
    fn reach(
        &self,
        source: &SourceView,
        target: &Target,
        t: &Ty,
        at: &At,
        inside: bool,
        seen: &mut HashSet<(String, String)>,
    ) -> Reach {
        match t {
            Ty::Unread => Reach::Holds,
            Ty::Through(v) | Ty::Holds(v) => {
                let inside = inside || matches!(t, Ty::Holds(_));
                v.iter()
                    .map(|t| self.reach(source, target, t, at, inside, seen))
                    .max()
                    .unwrap_or(Reach::No)
            }
            Ty::Func { shape, .. } => {
                if inside && target.shape.as_ref() == Some(shape) {
                    Reach::Holds
                } else {
                    Reach::Any
                }
            }
            Ty::Interface { elements, .. } => elements
                .iter()
                .map(|t| self.reach(source, target, t, at, inside, seen))
                .max()
                .unwrap_or(Reach::No)
                .max(Reach::Any),
            Ty::Named {
                package,
                name,
                args,
            } => {
                let given = args
                    .iter()
                    .map(|t| self.reach(source, target, t, at, true, seen))
                    .max()
                    .unwrap_or(Reach::No);
                if package.is_none() {
                    match &at.params {
                        Params::Function(p) if p.contains_key(name) => {
                            return p[name]
                                .as_ref()
                                .map_or(Reach::Any, |t| {
                                    self.reach(source, target, t, at, inside, seen)
                                })
                                .max(Reach::Any);
                        }
                        Params::Type(p) if p.contains(name) => return given,
                        _ => {}
                    }
                    if self.unqualified(source, at, name).is_none() {
                        return if name == "any" { Reach::Any } else { Reach::No };
                    }
                }
                self.places(source, at, package.as_deref(), name)
                    .iter()
                    .map(|p| self.declared(source, target, p, name, inside, seen))
                    .max()
                    .unwrap_or(Reach::Holds)
                    .max(given)
            }
        }
    }

    fn declared(
        &self,
        source: &SourceView,
        target: &Target,
        place: &Place,
        name: &str,
        inside: bool,
        seen: &mut HashSet<(String, String)>,
    ) -> Reach {
        if target.names.iter().any(|(p, n)| p == place && n == name) {
            return Reach::Holds;
        }
        let dir = match place {
            Place::Standard => return Reach::No,
            Place::Unknown => return Reach::Holds,
            // no import cycles: a package a home of the target imports cannot name the target
            Place::Outside(path) => {
                let imported = target.homes.iter().any(|h| {
                    self.package(source, h).is_some_and(|p| {
                        p.files
                            .iter()
                            .flat_map(|f| &f.imports)
                            .any(|i| i.path.as_deref() == Some(path))
                    })
                });
                return if imported { Reach::No } else { Reach::Holds };
            }
            Place::Project(dir) => dir,
        };
        if target.unknown {
            return Reach::Holds;
        }
        let Some(p) = self.package(source, dir) else {
            return Reach::Holds;
        };
        let Some(declared) = p.types.get(name) else {
            return Reach::Holds;
        };
        if !seen.insert((dir.clone(), name.to_string())) {
            return Reach::No;
        }
        declared
            .iter()
            .map(|d| {
                let at = At {
                    package: &p,
                    file: d.file,
                    params: Params::Type(&d.params),
                };
                match &d.ty {
                    t if d.alias => self.reach(source, target, t, &at, inside, seen),
                    // assignable to a func type written out, else only by a conversion
                    Ty::Func { shape, .. } => {
                        if target.unnamed && target.shape.as_ref() == Some(shape) {
                            Reach::Holds
                        } else {
                            Reach::Converts
                        }
                    }
                    Ty::Interface {
                        methods: true,
                        elements,
                    } => elements
                        .iter()
                        .map(|t| self.reach(source, target, t, &at, true, seen))
                        .filter(|r| *r == Reach::Holds)
                        .max()
                        .unwrap_or(Reach::Converts),
                    t => self.reach(source, target, t, &at, true, seen),
                }
            })
            .max()
            .unwrap_or(Reach::Holds)
    }

    /// Whether a name is a type a package of a file declares.
    pub(super) fn is_type(&self, source: &SourceView, file: &str, name: &str) -> bool {
        self.package(source, dir_of(file))
            .is_some_and(|p| p.types.contains_key(name))
    }

    /// Whether a value of each type, written in the function of a file, may bring in the option the function gives.
    pub(super) fn reaches<'t>(
        &'t self,
        source: &'t SourceView,
        file: &str,
        function: Node,
    ) -> impl Fn(Node) -> Reach + 't {
        let package = self.package(source, dir_of(file));
        let index = package
            .as_ref()
            .and_then(|p| p.files.iter().position(|f| f.path == file));
        let mut params: HashMap<String, Option<Ty>> = HashMap::new();
        for p in function
            .field("type_parameters")
            .into_iter()
            .flat_map(parts)
        {
            for n in p.fields("name") {
                params.insert(n.text(), p.field("type").map(read));
            }
        }
        if let Some(r) = function.field("receiver") {
            for a in r.descendants_of_type(&["type_arguments"]) {
                for n in a.descendants_of_type(&["type_identifier"]) {
                    params.insert(n.text(), None);
                }
            }
        }
        let result = function.field("result").map(|r| {
            let one = (r.kind() == "parameter_list")
                .then(|| parts(r).first().and_then(|p| p.field("type")))
                .flatten();
            read(one.unwrap_or(r))
        });
        let known = package.zip(index).map(|(package, file)| {
            let at = At {
                package: &package,
                file,
                params: Params::Function(&params),
            };
            let target = result
                .as_ref()
                .map(|r| self.target(source, r, &at))
                .unwrap_or_default();
            (package, file, target)
        });
        move |n| {
            let Some((package, file, target)) = &known else {
                return Reach::Holds;
            };
            let at = At {
                package,
                file: *file,
                params: Params::Function(&params),
            };
            self.reach(source, target, &read(n), &at, false, &mut HashSet::new())
        }
    }
}

/// The modules a go.mod names: its own, those it requires, and those it replaces, by a directory or by another module.
fn go_mod(text: &str, dir: &str, out: &mut Vec<Module>) {
    let mut block = String::new();
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or_default();
        let mut words: Vec<&str> = line
            .split_whitespace()
            .map(|w| w.trim_matches(['"', '\u{60}']))
            .collect();
        if words == [")"] {
            block.clear();
            continue;
        }
        if words.last() == Some(&"(") {
            block = words[0].to_string();
            continue;
        }
        let verb = if block.is_empty() {
            if words.is_empty() {
                continue;
            }
            words.remove(0).to_string()
        } else {
            block.clone()
        };
        let Some(path) = words.first() else { continue };
        let place = match verb.as_str() {
            "module" => Some(dir.to_string()),
            "require" => None,
            "replace" => words
                .iter()
                .position(|w| *w == "=>")
                .and_then(|i| words.get(i + 1))
                .filter(|p| p.starts_with("./") || p.starts_with("../"))
                .and_then(|p| {
                    let joined = crate::npath::join(&[dir, p]);
                    (!joined.starts_with("..")).then(|| match joined.trim_end_matches('/') {
                        "." | "" => String::new(),
                        d => format!("{d}/"),
                    })
                }),
            _ => continue,
        };
        out.push(Module {
            path: path.to_string(),
            dir: place,
            said_in: dir.to_string(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_paths_are_decoded_and_go_mod_names_its_modules() {
        assert_eq!(decoded("\"a/b\"").as_deref(), Some("a/b"));
        assert_eq!(decoded("\u{60}a/b\u{60}").as_deref(), Some("a/b"));
        assert_eq!(decoded("\"\\x61/\\u0062\\143\"").as_deref(), Some("a/bc"));
        assert_eq!(decoded("\"a\\q\""), None);
        let mut m = Vec::new();
        go_mod(
            "module \"myapp\" // own\n\ngo 1.22\n\nrequire (\n\tx.org/y v1.0.0\n)\nreplace x.org/z v1.0.0 => ../z\nreplace x.org/w => x.org/v v1.0.0\n",
            "a/",
            &mut m,
        );
        let got: Vec<(&str, Option<&str>)> = m
            .iter()
            .map(|m| (m.path.as_str(), m.dir.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("myapp", Some("a/")),
                ("x.org/y", None),
                ("x.org/z", Some("z/")),
                ("x.org/w", None)
            ]
        );
    }
}
