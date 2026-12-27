//! Languages skim records (src/lang/registry.ts) and the package layout of syntax languages.

pub mod args;
pub mod catalog;
pub mod compile_db;
pub mod layout;
pub mod occurrences;
pub mod overload;
pub mod scope;
pub mod specs;
pub mod sql;
pub mod syntax;
pub mod template;
pub mod tree;

/// Languages skim records for indexed files.
pub use crate::config::LANGUAGES;

pub type Lang = &'static str;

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
    let ext = skim_core::js::to_lower(&path[dot as usize + 1..]);
    BY_EXTENSION
        .iter()
        .find(|(e, _)| *e == ext)
        .map(|&(_, l)| l)
}

/// True for the languages the TypeScript compiler analyzes.
pub fn is_typescript_family(lang: Option<&str>) -> bool {
    matches!(lang, Some("typescript" | "javascript"))
}

/// The languages whose every call without a target is recorded as unresolved, unless it is known to be external or
/// builtin: only there can an answer say that all calls are resolved. A TS/JS call of a parameter leaves no trace.
pub fn records_unresolved(lang: Option<&str>) -> bool {
    matches!(lang, Some("go" | "python"))
}

pub fn is_syntax_language(lang: Option<&str>) -> bool {
    matches!(lang, Some(l) if SYNTAX.contains(&l))
}

/// How deep skim analyzes a language: "types", "syntax" or "none".
pub fn depth_of(lang: &str) -> &'static str {
    let l = Some(lang);
    if is_typescript_family(l) {
        "types"
    } else if is_syntax_language(l) || lang == "sql" {
        "syntax"
    } else {
        "none"
    }
}
