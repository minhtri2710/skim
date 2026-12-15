//! The tree-sitter grammar of each syntax language. C files use the C++ grammar, as in the reference.

use tree_sitter::Language;

unsafe extern "C" {
    fn tree_sitter_cpp() -> *const tree_sitter::ffi::TSLanguage;
    fn tree_sitter_c_sharp() -> *const tree_sitter::ffi::TSLanguage;
    fn tree_sitter_dart() -> *const tree_sitter::ffi::TSLanguage;
    fn tree_sitter_kotlin() -> *const tree_sitter::ffi::TSLanguage;
    fn tree_sitter_swift() -> *const tree_sitter::ffi::TSLanguage;
    fn tree_sitter_elixir() -> *const tree_sitter::ffi::TSLanguage;
}

/// Grammar names (the reference's GRAMMAR keys) in sorted order.
pub const NAMES: [&str; 16] = [
    "bash", "c", "cpp", "csharp", "dart", "elixir", "go", "java", "kotlin", "lua", "php", "python",
    "ruby", "rust", "scala", "swift",
];

/// The grammar of a syntax language name, or None for other names.
pub fn language(name: &str) -> Option<Language> {
    // SAFETY: each symbol is a tree-sitter parser compiled by build.rs from the vendored sources; it returns a
    // pointer to a static TSLanguage valid for the program's lifetime.
    let raw = |f: unsafe extern "C" fn() -> *const tree_sitter::ffi::TSLanguage| unsafe {
        Language::from_raw(f())
    };
    Some(match name {
        "python" => tree_sitter_python::LANGUAGE.into(),
        "go" => tree_sitter_go::LANGUAGE.into(),
        "java" => tree_sitter_java::LANGUAGE.into(),
        "rust" => tree_sitter_rust::LANGUAGE.into(),
        "ruby" => tree_sitter_ruby::LANGUAGE.into(),
        "php" => tree_sitter_php::LANGUAGE_PHP.into(),
        "bash" => tree_sitter_bash::LANGUAGE.into(),
        "lua" => tree_sitter_lua::LANGUAGE.into(),
        "scala" => tree_sitter_scala::LANGUAGE.into(),
        "cpp" | "c" => raw(tree_sitter_cpp),
        "csharp" => raw(tree_sitter_c_sharp),
        "dart" => raw(tree_sitter_dart),
        "kotlin" => raw(tree_sitter_kotlin),
        "swift" => raw(tree_sitter_swift),
        "elixir" => raw(tree_sitter_elixir),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_grammar_loads_and_parses() {
        for name in super::NAMES {
            let lang = super::language(name).unwrap();
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&lang).unwrap();
            let tree = parser.parse("x", None).unwrap();
            assert!(tree.root_node().end_byte() <= 1, "{name}");
        }
        assert!(super::language("css").is_none());
    }
}
