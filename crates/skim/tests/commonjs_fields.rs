//! module.exports where a class runs its code at once: in a field, a static block or a computed field name of a
//! CommonJS file. The wanted types are those of TypeScript 5.9.3.

mod support;

use serde_json::Value;
use skim::tmpdir::TmpDir;
use support::{skim, write_file};

/// File, its text, a field of it and the type of that field.
const FIELDS: &[(&str, &str, &str, &str)] = &[
    (
        "set.js",
        "class K { x = (module.exports.f = 1); }",
        "K.x",
        "number",
    ),
    (
        "static.js",
        "class K { static x = (module.exports.f = 1); }",
        "K.x",
        "number",
    ),
    (
        "private.js",
        "class K { #x = (module.exports.f = 1); }",
        "K.#x",
        "number",
    ),
    (
        "block.js",
        "class K { x = 1; static { module.exports.f = 1; } }",
        "K.x",
        "number",
    ),
    (
        "computed.js",
        "class K { x = 1; [module.exports.f = 1] = 2; }",
        "K.x",
        "number",
    ),
    (
        "whole.js",
        "class K { x = (module.exports = { f: 1 }); }",
        "K.x",
        "{ f: number; }",
    ),
    (
        "chain.js",
        "class K { x = (module.exports = exports = { f: 1 }); }",
        "K.x",
        "{ f: number; }",
    ),
    (
        "read.js",
        "class K { static v = module.exports.v; }\nmodule.exports = { K, v: 1 };",
        "K.v",
        "number",
    ),
    (
        "self.js",
        "class K { x = module.exports.version; }\nmodule.exports = K;",
        "K.x",
        "any",
    ),
    (
        "optional.js",
        "class K { x = \"a\" + module?.exports.v; }\nexports.v = 1;",
        "K.x",
        "string",
    ),
    (
        "cast.js",
        "class K { x = /** @type {number} */ (module.exports.v); }\nexports.v = 1;",
        "K.x",
        "number",
    ),
    // the same property under another name
    (
        "alias.js",
        "const m = module;\nclass K { static v = m.exports.v; }\nmodule.exports = { K, v: 1 };",
        "K.v",
        "number",
    ),
    (
        "brackets.js",
        "class K { static v = (module).exports.v; }\nmodule.exports = { K, v: 1 };",
        "K.v",
        "number",
    ),
    (
        "call.js",
        "function f() { return module; }\nclass K { static v = f().exports.v; }\nmodule.exports = { K, v: 1 };",
        "K.v",
        "number",
    ),
    // a property of the class's own by that name, before and behind its use
    (
        "own.js",
        "class K { exports = 1; x = this.exports; }\nexports.v = 1;",
        "K.x",
        "number",
    ),
    (
        "below.js",
        "class K { static x = K.exports; static exports = 1; }\nexports.v = 1;",
        "K.x",
        "number",
    ),
    (
        "ext.cjs",
        "class K { x = (module.exports.f = 1); }",
        "K.x",
        "number",
    ),
];

#[test]
fn a_class_field_may_use_module_exports() {
    let root = TmpDir::canonical("commonjs-fields");
    write_file(
        &root,
        "tsconfig.json",
        "{\"compilerOptions\":{\"allowJs\":true,\"target\":\"es2022\"}}\n",
    );
    write_file(
        &root,
        "good.ts",
        "export function good(a: number): number {\n  return a;\n}\n",
    );
    for (file, text, ..) in FIELDS {
        write_file(&root, file, &format!("{text}\n"));
    }
    let r = skim(&root, &["index"]);
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    let signature = |file: &str, name: &str| {
        let r = skim(&root, &["outline", file, "--json"]);
        assert_eq!(r.code, 0, "{file}: {}{}", r.stdout, r.stderr);
        let v: Value = serde_json::from_str(&r.stdout).unwrap();
        let target = format!("{file}:{name}");
        let symbols = v["data"]["symbols"].as_array().unwrap();
        let found = symbols.iter().find(|s| s["target"] == *target);
        found.map(|s| s["signature"].as_str().unwrap().to_string())
    };
    let mut bad = Vec::new();
    for (file, _, name, want) in FIELDS {
        let got = signature(file, name);
        if got.as_deref() != Some(*want) {
            bad.push(format!("{file} {name}: {got:?}, not {want}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    assert_eq!(
        signature("good.ts", "good").as_deref(),
        Some("(a: number) => number")
    );
}
