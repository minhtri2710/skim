//! Languages skim records (src/lang/registry.ts) and the package layout of syntax languages.

pub mod args;
pub mod catalog;
pub mod compile_db;
pub mod layout;
pub mod occurrences;
pub mod scope;
pub mod specs;
pub mod sql;
pub mod syntax;
pub mod template;
pub mod tree;

/// Languages skim records for indexed files.
pub use crate::config::LANGUAGES;

/// The language of a recorded file: a LANGUAGES entry, or the value the reference's extension table yields for
/// an extension naming an Object.prototype member ("constructor", "__proto__"), which no SQLite binding accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    Known(&'static str),
    ProtoMember,
}

impl Lang {
    pub fn name(self) -> Option<&'static str> {
        match self {
            Lang::Known(n) => Some(n),
            Lang::ProtoMember => None,
        }
    }
}

const BY_EXTENSION: &[(&str, &str)] = &[
    ("ts", "typescript"),
    ("tsx", "typescript"),
    ("mts", "typescript"),
    ("cts", "typescript"),
    ("js", "javascript"),
    ("jsx", "javascript"),
    ("mjs", "javascript"),
    ("cjs", "javascript"),
    ("py", "python"),
    ("pyi", "python"),
    ("go", "go"),
    ("java", "java"),
    ("rs", "rust"),
    ("rb", "ruby"),
    ("php", "php"),
    ("cs", "csharp"),
    ("cpp", "cpp"),
    ("cc", "cpp"),
    ("cxx", "cpp"),
    ("hpp", "cpp"),
    ("hh", "cpp"),
    ("hxx", "cpp"),
    ("c", "c"),
    ("h", "c"),
    ("sh", "bash"),
    ("bash", "bash"),
    ("css", "css"),
    ("scss", "css"),
    ("kt", "kotlin"),
    ("kts", "kotlin"),
    ("swift", "swift"),
    ("scala", "scala"),
    ("lua", "lua"),
    ("dart", "dart"),
    ("ex", "elixir"),
    ("exs", "elixir"),
    ("pl", "perl"),
    ("pm", "perl"),
    ("sql", "sql"),
];

/// Languages analyzed with tree-sitter (provenance "syntax"); TS/JS use the compiler (provenance "type").
pub const SYNTAX: &[&str] = &[
    "python", "go", "java", "rust", "ruby", "php", "csharp", "cpp", "c", "bash", "kotlin", "swift",
    "scala", "dart", "elixir", "lua",
];

/// Language of a path by its extension, or None when skim does not record it.
pub fn language_of(path: &str) -> Option<Lang> {
    let slash = path.rfind('/').map_or(-1, |i| i as i64);
    let dot = path.rfind('.').map_or(-1, |i| i as i64);
    if dot <= slash + 1 {
        return None;
    }
    let ext = crate::js::to_lower(&path[dot as usize + 1..]);
    if ext == "constructor" || ext == "__proto__" {
        return Some(Lang::ProtoMember);
    }
    BY_EXTENSION
        .iter()
        .find(|(e, _)| *e == ext)
        .map(|(_, l)| Lang::Known(l))
}

/// True for the languages the TypeScript compiler analyzes.
pub fn is_typescript_family(lang: Option<Lang>) -> bool {
    matches!(lang, Some(Lang::Known("typescript" | "javascript")))
}

pub fn is_syntax_language(lang: Option<Lang>) -> bool {
    matches!(lang, Some(Lang::Known(l)) if SYNTAX.contains(&l))
}

/// How deep skim analyzes a language: "types", "syntax" or "none".
pub fn depth_of(lang: &str) -> &'static str {
    let l = Some(Lang::Known(
        LANGUAGES
            .iter()
            .copied()
            .find(|x| *x == lang)
            .unwrap_or("css"),
    ));
    if is_typescript_family(l) {
        "types"
    } else if is_syntax_language(l) || lang == "sql" {
        "syntax"
    } else {
        "none"
    }
}
