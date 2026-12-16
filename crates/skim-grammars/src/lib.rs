//! The tree-sitter grammar of each syntax language. C files use the C++ grammar, as in the reference.

use tree_sitter::Language;

/// Grammar names (the reference's GRAMMAR keys) in sorted order.
pub const NAMES: [&str; 16] = [
    "bash", "c", "cpp", "csharp", "dart", "elixir", "go", "java", "kotlin", "lua", "php", "python",
    "ruby", "rust", "scala", "swift",
];

/// The grammar of a syntax language name, or None for other names.
pub fn language(name: &str) -> Option<Language> {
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
        "cpp" | "c" => tree_sitter_cpp::LANGUAGE.into(),
        "csharp" => tree_sitter_c_sharp::LANGUAGE.into(),
        "dart" => tree_sitter_dart::LANGUAGE.into(),
        "kotlin" => tree_sitter_kotlin_ng::LANGUAGE.into(),
        "swift" => tree_sitter_swift::LANGUAGE.into(),
        "elixir" => tree_sitter_elixir::LANGUAGE.into(),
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
