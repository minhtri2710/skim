//! Compiles the vendored grammars (vendor/<name>/src): the versions skim pins have no crate for tree-sitter 0.25.
//! cpp tree-sitter-cpp@12bd6f7 and c-sharp tree-sitter-c-sharp@485f0ba (the commits @vscode/tree-sitter-wasm 0.3.1
//! builds), dart UserNobody14/tree-sitter-dart@d4d8f3e, kotlin tree-sitter-kotlin 0.3.8 (npm), swift
//! tree-sitter-swift 0.4.3 and elixir tree-sitter-elixir 0.1.1 (crates.io sources, whose bindings need tree-sitter < 0.21).

fn main() {
    for name in ["cpp", "c-sharp", "dart", "kotlin", "swift", "elixir"] {
        let src = std::path::Path::new("vendor").join(name).join("src");
        println!("cargo:rerun-if-changed={}", src.display());
        let mut build = cc::Build::new();
        build
            .include(&src)
            .file(src.join("parser.c"))
            .warnings(false)
            .flag_if_supported("-std=c11");
        let scanner = src.join("scanner.c");
        if scanner.exists() {
            build.file(scanner);
        }
        build.compile(&format!("skim_grammar_{}", name.replace('-', "_")));
    }
}
