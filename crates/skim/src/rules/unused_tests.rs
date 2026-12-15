//! The unused rules end to end (test/unused.test.ts).

use std::path::PathBuf;

use serde_json::json;

use super::check::run_checks;
use crate::nav::nav_tests::{at, indexed};
use crate::slice::graph::CallGraph;

type Files = Vec<(String, String)>;

fn pretty(v: serde_json::Value) -> String {
    serde_json::to_string_pretty(&v).unwrap()
}

fn f(path: &str, text: &str) -> (String, String) {
    (path.to_string(), text.to_string())
}

/// base with the extra files replacing or adding by path.
fn with(base: &Files, extra: Files) -> Files {
    let mut out: Files = base
        .iter()
        .filter(|(p, _)| !extra.iter().any(|(q, _)| q == p))
        .cloned()
        .collect();
    out.extend(extra);
    out
}

fn workspace(name: &str, files: &Files) -> String {
    let root: PathBuf =
        std::env::temp_dir().join(format!("skim-unused-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (path, text) in files {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    std::fs::canonicalize(&root)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn unused(name: &str, files: &Files) -> Vec<String> {
    let root = workspace(name, files);
    let (ws, store) = indexed(&root);
    let graph = CallGraph::new(&store);
    let mut out: Vec<String> = run_checks(&ws, &store, &ws.root, &graph)
        .unwrap()
        .into_iter()
        .filter(|f| f.rule_id.starts_with("unused:"))
        .map(|f| {
            let pkg = if f.rule_id == "unused:dependency" {
                format!(" {}", at(&f.evidence, &["package"]).as_str().unwrap())
            } else {
                String::new()
            };
            format!(
                "{} {}:{}{pkg}",
                f.rule_id, f.location.file, f.location.start_line
            )
        })
        .collect();
    out.sort_by(|a, b| crate::js::cmp_utf16(a, b));
    let _ = std::fs::remove_dir_all(&root);
    out
}

fn tsconfig() -> String {
    pretty(
        json!({ "compilerOptions": { "strict": true, "module": "ESNext", "moduleResolution": "Bundler", "target": "ESNext", "noEmit": true } }),
    )
}

fn base() -> Files {
    vec![
        f("tsconfig.json", &tsconfig()),
        f(
            "package.json",
            &pretty(json!({
                "name": "app",
                "main": "dist/index.js",
                "scripts": { "lint": "eslint src", "build": "tsc -p ." },
                "dependencies": { "express": "4", "left-pad": "1" },
                "devDependencies": { "eslint": "9", "typescript": "5", "@types/express": "4" },
            })),
        ),
        f(
            "node_modules/eslint/package.json",
            &pretty(json!({ "name": "eslint", "bin": { "eslint": "bin/eslint.js" } })),
        ),
        f(
            "node_modules/typescript/package.json",
            &pretty(
                json!({ "name": "typescript", "bin": { "tsc": "bin/tsc", "tsserver": "bin/tsserver" } }),
            ),
        ),
        f(
            "src/index.ts",
            "import express from \"express\";\nimport { used } from \"./lib\";\nimport type { Shape } from \"./shapes\";\n\nexport const app = express();\nexport function area(s: Shape): number {\n  return used(s.size);\n}\n",
        ),
        f(
            "src/lib.ts",
            "export function used(n: number): number {\n  return n * 2;\n}\n\nexport function neverCalled(): number {\n  return 1;\n}\n",
        ),
        f(
            "src/shapes.ts",
            "export interface Shape {\n  size: number;\n}\n\nexport interface Orphaned {\n  size: number;\n}\n",
        ),
        f("src/dead.ts", "export const forgotten = 1;\n"),
        f(
            "src/lib.test.ts",
            "import { used } from \"./lib\";\nexport const checked = used(2);\n",
        ),
        f("py/app/__main__.py", "from app import util\nutil.run()\n"),
        f("py/app/util.py", "def run():\n    pass\n"),
        f("py/app/stale.py", "def old():\n    pass\n"),
    ]
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn unused_files_exports_and_dependencies() {
    assert_eq!(
        unused("a", &base()),
        strs(&[
            "unused:dependency package.json:10 left-pad",
            "unused:export src/lib.ts:5",
            "unused:export src/shapes.ts:5",
            "unused:file py/app/stale.py:1",
            "unused:file src/dead.ts:1"
        ])
    );
}

#[test]
fn entries_make_a_file_reachable_and_null_turns_a_rule_off() {
    let files = with(
        &base(),
        vec![f(
            ".skim-rules.yaml",
            "entries: [\"^src/dead[.]ts$\", \"^py/app/stale[.]py$\"]\nunusedDependency: null\nunusedExport: null\n",
        )],
    );
    assert_eq!(unused("b", &files), Vec::<String>::new());
}

#[test]
fn a_bin_is_an_entry_file_and_a_reexport_is_a_use() {
    let files = with(
        &base(),
        vec![
            f(
                "package.json",
                &pretty(
                    json!({ "name": "app", "bin": { "app": "./src/run.ts" }, "dependencies": {} }),
                ),
            ),
            f(
                "src/run.ts",
                "import { neverCalled } from \"./barrel\";\nneverCalled();\n",
            ),
            f("src/barrel.ts", "export { neverCalled } from \"./lib\";\n"),
        ],
    );
    assert_eq!(
        unused("c", &files),
        strs(&[
            "unused:export src/shapes.ts:5",
            "unused:file py/app/stale.py:1",
            "unused:file src/dead.ts:1"
        ])
    );
}

#[test]
fn python_entries_css_imports_jsx_runtime_scoped_clis_and_config_subpaths_are_uses() {
    let files = with(
        &base(),
        vec![
            f(
                "tsconfig.json",
                &pretty(
                    json!({ "compilerOptions": { "strict": true, "module": "ESNext", "moduleResolution": "Bundler", "target": "ESNext", "noEmit": true, "jsx": "react-jsx" } }),
                ),
            ),
            f(
                "package.json",
                &pretty(json!({
                    "name": "app",
                    "main": "dist/index.js",
                    "scripts": { "lint": "biome check src", "build": "tsc -p ." },
                    "dependencies": { "express": "4", "left-pad": "1", "react": "19", "tailwindcss": "4" },
                    "devDependencies": { "typescript": "5", "@types/express": "4", "@biomejs/biome": "2", "@acme/prettier-plugin": "1" },
                })),
            ),
            f(
                ".prettierrc.json",
                &pretty(json!({ "plugins": ["@acme/prettier-plugin/sorted"] })),
            ),
            f("src/style.css", "@import \"tailwindcss\";\n"),
            f("src/main.tsx", "export const View = () => <div />;\n"),
            f(
                "py/tool.py",
                "def main():\n    pass\n\n\nif __name__ == \"__main__\":\n    main()\n",
            ),
            f("py/alembic/env.py", "def run():\n    pass\n"),
            f("py/alembic/versions/001_init.py", "revision = \"001\"\n"),
        ],
    );
    assert_eq!(
        unused("d", &files),
        strs(&[
            "unused:dependency package.json:10 left-pad",
            "unused:export src/lib.ts:5",
            "unused:export src/shapes.ts:5",
            "unused:file py/app/stale.py:1",
            "unused:file src/dead.ts:1"
        ])
    );
}

fn members() -> Files {
    vec![
        f("tsconfig.json", &tsconfig()),
        f(
            "package.json",
            &pretty(json!({ "name": "members", "private": true })),
        ),
        f(
            "src/main.ts",
            &[
                "import { Billing, type Charger } from \"./billing\";",
                "import { Color } from \"./color\";",
                "import { Bag } from \"./bag\";",
                "import { OrdersController } from \"./orders\";",
                "",
                "const c: Charger = new Billing();",
                "c.charge(1);",
                "export const red = Color.Red;",
                "export const bag = new Bag().get(\"a\");",
                "export const ctl = new OrdersController();",
                "",
            ]
            .join("\n"),
        ),
        f(
            "src/billing.ts",
            &[
                "export interface Charger {",
                "  charge(n: number): void;",
                "}",
                "",
                "export class Billing implements Charger {",
                "  charge(n: number): void {",
                "    this.log(n);",
                "  }",
                "",
                "  private log(n: number): void {",
                "    console.log(n);",
                "  }",
                "",
                "  private stale(): void {}",
                "}",
                "",
            ]
            .join("\n"),
        ),
        f("src/color.ts", "export enum Color {\n  Red,\n  Green,\n}\n"),
        f(
            "src/bag.ts",
            &[
                "export class Bag {",
                "  private a = 1;",
                "  private b = 2;",
                "  get(key: string): number {",
                "    return (this as Record<string, number>)[key] ?? 0;",
                "  }",
                "}",
                "",
            ]
            .join("\n"),
        ),
        f(
            "src/orders.ts",
            &[
                "import { Get } from \"@nestjs/common\";",
                "",
                "export class OrdersController {",
                "  @Get(\":id\")",
                "  find(): string {",
                "    return \"x\";",
                "  }",
                "}",
                "",
            ]
            .join("\n"),
        ),
        f(
            "java/src/App.java",
            &[
                "public class App {",
                "  private final Repo repo = new Repo();",
                "",
                "  public static void main(String[] args) {",
                "    new App().start();",
                "  }",
                "",
                "  void start() {",
                "    repo.load();",
                "  }",
                "",
                "  private void orphan() {}",
                "}",
                "",
            ]
            .join("\n"),
        ),
        f("java/src/Repo.java", "class Repo {\n  void load() {}\n}\n"),
        f(
            "py/__main__.py",
            "from svc import Svc, Dyn\nSvc().run()\nDyn().get('x')\n",
        ),
        f(
            "py/svc.py",
            &[
                "class Svc:",
                "    def run(self):",
                "        return self._helper()",
                "",
                "    def _helper(self):",
                "        return 1",
                "",
                "    def _dead(self):",
                "        return 2",
                "",
                "",
                "class Dyn:",
                "    def get(self, name):",
                "        return getattr(self, name)",
                "",
                "    def _hidden(self):",
                "        return 3",
                "",
            ]
            .join("\n"),
        ),
        f(
            "cs/Worker.cs",
            "public class Worker {\n  public void Run() { Step(); }\n  private void Step() {}\n  private void Gone() {}\n}\n",
        ),
        f(
            "kt/Job.kt",
            "class Job {\n  fun run() { step() }\n  private fun step() {}\n  private fun gone() {}\n}\n",
        ),
    ]
}

#[test]
fn unused_private_methods_and_enum_members() {
    assert_eq!(
        unused("e", &members()),
        strs(&[
            "unused:class-member cs/Worker.cs:4",
            "unused:class-member java/src/App.java:12",
            "unused:class-member kt/Job.kt:4",
            "unused:class-member py/svc.py:8",
            "unused:class-member src/billing.ts:14",
            "unused:enum-member src/color.ts:3"
        ])
    );
}

#[test]
fn public_members_of_an_exposed_class_are_api_unless_the_package_is_private() {
    let files = |private: bool| {
        let mut pkg = json!({ "name": "calc", "main": "src/index.ts" });
        if private {
            pkg["private"] = json!(true);
        }
        vec![
            f("tsconfig.json", &tsconfig()),
            f("package.json", &pretty(pkg)),
            f(
                "src/index.ts",
                "export class Calc {\n  add(a: number): number {\n    return a + 1;\n  }\n\n  reset(): void {}\n}\n\nexport const two = new Calc().add(1);\n",
            ),
        ]
    };
    assert_eq!(unused("f1", &files(false)), Vec::<String>::new());
    assert_eq!(
        unused("f2", &files(true)),
        strs(&["unused:class-member src/index.ts:6"])
    );
}

#[test]
fn null_turns_the_member_rules_off() {
    let off = with(
        &members(),
        vec![f(
            ".skim-rules.yaml",
            "unusedClassMember: null\nunusedEnumMember: null\n",
        )],
    );
    assert_eq!(unused("g", &off), Vec::<String>::new());
}

#[test]
fn go_and_python_exports() {
    let files = vec![
        f("go.mod", "module ex.com/app\n\ngo 1.21\n"),
        f(
            "lib/a.go",
            "package lib\n\ntype Thing struct{ N int }\n\nfunc Used() int { return 1 }\nfunc Unused() int { return 2 }\nfunc local() {}\nfunc ByName() {}\n",
        ),
        f(
            "lib/b.go",
            "package lib\n\nfunc InPackageOnly() int { return Used() }\n",
        ),
        f(
            "lib/a_test.go",
            "package lib\n\nimport \"testing\"\n\nfunc TestUsed(t *testing.T) {}\nfunc Helper() {}\n",
        ),
        f(
            "lib/gen.go",
            "// Code generated by stringer. DO NOT EDIT.\n\npackage lib\n\nfunc Generated() {}\n",
        ),
        f(
            "cmd/app/main.go",
            "package main\n\nimport \"ex.com/app/lib\"\n\nfunc main() { _ = lib.Used(); var t lib.Thing; _ = t; f := \"ByName\"; _ = f }\nfunc Helper() {}\n",
        ),
        f("pylib/go.mod", "module ex.com/pylib\n\ngo 1.21\n"),
        f("pylib/api/api.go", "package api\n\nfunc Public() {}\n"),
        f("pylib/internal/x/x.go", "package x\n\nfunc Hidden() {}\n"),
        f(
            "py/app/__main__.py",
            "from app.util import run, Config\nrun(Config())\n",
        ),
        f(
            "py/app/util.py",
            "__all__ = ['listed']\n\n\ndef run(c):\n    pass\n\n\ndef stale():\n    pass\n\n\ndef listed():\n    pass\n\n\nclass Config:\n    pass\n\n\nclass Old:\n    pass\n\n\ndef _private():\n    pass\n\n\n@functools.cache\ndef job():\n    pass\n\n\ndef hook():\n    pass\n",
        ),
        f(
            "Procfile",
            "worker: python -c \"from app.util import hook; hook()\"\n",
        ),
    ];
    let got: Vec<String> = unused("h", &files)
        .into_iter()
        .filter(|x| x.starts_with("unused:export"))
        .collect();
    assert_eq!(
        got,
        strs(&[
            "unused:export lib/a.go:6",
            "unused:export lib/b.go:3",
            "unused:export py/app/util.py:20",
            "unused:export py/app/util.py:8",
            "unused:export pylib/internal/x/x.go:3"
        ])
    );
}

#[test]
fn framework_pages_routes_configs_stories_migrations_and_seeds_are_entry_files() {
    let entries = [
        "web/app/page.tsx",
        "web/app/blog/[slug]/layout.tsx",
        "web/app/api/users/route.ts",
        "web/app/(shop)/loading.tsx",
        "web/app/error.tsx",
        "web/src/middleware.ts",
        "web/pages/about.tsx",
        "web/pages/api/hello.ts",
        "web/vite.config.ts",
        "web/vitest.config.mts",
        "web/jest.setup.ts",
        "web/playwright.config.ts",
        "web/tailwind.config.js",
        "web/postcss.config.cjs",
        "web/.eslintrc.cjs",
        "web/eslint.config.mjs",
        "web/babel.config.js",
        "web/next.config.mjs",
        "web/nuxt.config.ts",
        "web/src/Button.stories.tsx",
        "web/.storybook/main.ts",
        "web/prisma/seed.ts",
        "web/migrations/20240101-create-users.js",
        "web/db/seeders/20240101-users.js",
    ];
    let mut files = vec![
        f(
            "tsconfig.json",
            &pretty(
                json!({ "compilerOptions": { "strict": true, "module": "ESNext", "moduleResolution": "Bundler", "target": "ESNext", "noEmit": true, "jsx": "preserve", "allowJs": true } }),
            ),
        ),
        f(
            "package.json",
            &pretty(json!({ "name": "web", "private": true })),
        ),
    ];
    files.extend(entries.iter().map(|e| f(e, "export default {};\n")));
    files.push(f("web/app/components/orphan.tsx", "export default {};\n"));
    let got: Vec<String> = unused("i", &files)
        .into_iter()
        .filter(|x| x.starts_with("unused:file"))
        .collect();
    assert_eq!(got, strs(&["unused:file web/app/components/orphan.tsx:1"]));
}

#[test]
fn tool_configs_are_read_statically() {
    let pkg = pretty(json!({
        "name": "mono",
        "private": true,
        "devDependencies": {
            "@nx/esbuild": "20",
            "@nx/eslint-plugin": "20",
            "@vitejs/plugin-react": "4",
            "autoprefixer": "10",
            "babel-loader": "9",
            "is-odd": "3",
            "jest-environment-jsdom": "29",
            "left-pad": "1",
            "postcss-nested": "6",
            "tailwindcss": "4",
            "ts-jest": "29",
            "vite": "6",
        },
    }));
    let files = vec![
        // the root configs are outside the tsconfig program, so no import edge names their packages
        f("tsconfig.json", &pretty(json!({ "compilerOptions": { "strict": true, "module": "ESNext", "moduleResolution": "Bundler", "target": "ESNext", "noEmit": true, "allowJs": true }, "include": ["src", "apps"] }))),
        f("package.json", &pkg),
        f(
            "vite.config.ts",
            &[
                "import { defineConfig } from \"vite\";",
                "import react from \"@vitejs/plugin-react\";",
                "import { resolve } from \"node:path\";",
                "// built with \"left-pad\" once",
                "export default defineConfig({ plugins: [react()], build: { rollupOptions: { input: { admin: resolve(__dirname, \"src/admin-entry.ts\") } } } });",
            ]
            .join("\n"),
        ),
        f("postcss.config.cjs", "/* require(\"is-odd\") */\nconst nested = require(\"postcss-nested\");\nmodule.exports = { plugins: { tailwindcss: {}, autoprefixer: {} } };\n"),
        f("rollup.config.mjs", "export default { input: \"src/bundle-main.ts\" };\n"),
        f(".eslintrc.json", &pretty(json!({ "plugins": ["@nx"] }))),
        f("apps/api/project.json", &pretty(json!({ "name": "api", "targets": { "build": { "executor": "@nx/esbuild:esbuild" } } }))),
        f("apps/web/jest.config.ts", "export default { preset: \"./jest.preset.js\", globalSetup: \"<rootDir>/support/global-setup.ts\", testEnvironment: \"jsdom\", transform: { \"^.+\\\\.tsx?$\": \"ts-jest\" } };\n"),
        f("apps/web/jest.preset.js", "module.exports = {};\n"),
        f("apps/web/support/global-setup.ts", "export default async function setup(): Promise<void> {}\n"),
        f("apps/web/support/orphan.ts", "export const orphan = 1;\n"),
        f("apps/web/webpack.config.js", "module.exports = { entry: \"./src/boot.ts\", module: { rules: [{ test: /\\.ts$/, loader: \"babel\" }] } };\n"),
        f("apps/web/src/boot.ts", "export const boot = 1;\n"),
        f("src/admin-entry.ts", "export const admin = 1;\n"),
        f("src/bundle-main.ts", "export const bundle = 1;\n"),
    ];
    let line = |name: &str| {
        pkg.split('\n')
            .position(|l| l.contains(&format!("\"{name}\"")))
            .unwrap()
            + 1
    };
    assert_eq!(
        unused("j", &files),
        vec![
            format!("unused:dependency package.json:{} is-odd", line("is-odd")),
            format!(
                "unused:dependency package.json:{} left-pad",
                line("left-pad")
            ),
            "unused:file apps/web/support/orphan.ts:1".to_string()
        ]
    );
}
