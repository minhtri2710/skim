//! The unused rules end to end (test/unused.test.ts).

use serde_json::json;

use super::check::run_checks;
use crate::nav::nav_tests::{at, indexed};
use crate::slice::graph::CallGraph;
use crate::tmpdir::TmpDir;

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

fn workspace(name: &str, files: &Files) -> TmpDir {
    let root = TmpDir::canonical(&format!("unused-{name}"));
    for (path, text) in files {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    root
}

fn unused(name: &str, files: &Files) -> Vec<String> {
    let root = workspace(name, files);
    let (ws, store) = indexed(root.str());
    let graph = CallGraph::new(&store);
    let mut out: Vec<String> = run_checks(&ws, &store, &ws.root, &graph, None)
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
    out.sort_by(|a, b| skim_core::js::cmp_utf16(a, b));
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

#[test]
fn a_worker_started_in_a_tsx_or_jsx_file_is_used() {
    let files = vec![
        f(
            "tsconfig.json",
            &pretty(json!({ "compilerOptions": { "allowJs": true, "jsx": "react-jsx" } })),
        ),
        f(
            "package.json",
            &pretty(json!({ "name": "app", "private": true, "main": "src/main.tsx" })),
        ),
        f(
            "src/main.tsx",
            "import \"./old\";\nexport const View = () => <p title=\"it's\">{String(new Worker(new URL(\"./typed.ts\", import.meta.url)))}</p>;\n",
        ),
        f(
            "src/old.jsx",
            "export default <p>it's {String(new Worker(new URL(\"./plain.ts\", import.meta.url)))}</p>;\n",
        ),
        f("src/typed.ts", "postMessage(1);\nexport {};\n"),
        f("src/plain.ts", "postMessage(2);\nexport {};\n"),
    ];
    let files: Vec<String> = unused("workers-jsx", &files)
        .into_iter()
        .filter(|l| l.starts_with("unused:file"))
        .collect();
    assert_eq!(files, strs(&[]));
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

fn mono_tsconfig() -> String {
    pretty(json!({
        "compilerOptions": {
            "strict": true, "module": "ESNext", "moduleResolution": "Bundler", "target": "ESNext", "noEmit": true,
            "allowJs": true, "baseUrl": ".", "paths": { "@acme/lib": ["packages/lib/src/index.ts"] }
        },
        "include": ["packages", "apps", "app", "src", "scripts"]
    }))
}

fn mono(workspaces: Files) -> Files {
    let mut files = vec![
        f("tsconfig.json", &mono_tsconfig()),
        f(
            "packages/lib/package.json",
            &pretty(json!({ "name": "@acme/lib", "version": "1.0.0", "main": "src/index.ts" })),
        ),
        f("packages/lib/src/index.ts", "export const util = 1;\n"),
        f(
            "apps/web/package.json",
            &pretty(json!({
                "name": "web",
                "private": true,
                "dependencies": { "@acme/lib": "workspace:*", "@acme/ghost": "workspace:*" }
            })),
        ),
        f(
            "apps/web/src/index.ts",
            "import { util } from \"@acme/lib\";\nexport const value = util;\n",
        ),
    ];
    files.extend(workspaces);
    files
}

#[test]
fn workspace_packages_resolve_internally_and_only_unimported_ones_are_unused() {
    let pnpm = mono(vec![
        f(
            "package.json",
            &pretty(json!({ "name": "root", "private": true })),
        ),
        f(
            "pnpm-workspace.yaml",
            "packages:\n  - \"packages/*\"\n  - \"apps/*\"\n",
        ),
    ]);
    let wanted = vec!["unused:dependency apps/web/package.json:6 @acme/ghost".to_string()];
    assert_eq!(unused("ws-pnpm", &pnpm), wanted);
    let npm = mono(vec![f(
        "package.json",
        &pretty(json!({ "name": "root", "private": true, "workspaces": ["packages/*", "apps/*"] })),
    )]);
    assert_eq!(unused("ws-npm", &npm), wanted);
    let object_form = mono(vec![f(
        "package.json",
        &pretty(
            json!({ "name": "root", "private": true, "workspaces": { "packages": ["packages/*", "apps/*"] } }),
        ),
    )]);
    assert_eq!(unused("ws-object", &object_form), wanted);
}

#[test]
fn a_workspace_glob_negation_leaves_the_package_out_of_the_workspace() {
    use crate::rules::monorepo::workspace_dirs;
    let dirs = ["packages/a/", "packages/b/", "apps/web/"];
    let globs = vec!["packages/*".to_string(), "!packages/b".to_string()];
    let got = workspace_dirs("", &globs, &dirs);
    assert!(
        got.contains("packages/a/") && !got.contains("packages/b/") && !got.contains("apps/web/")
    );
    let nested = workspace_dirs("", &["**/web".to_string()], &dirs);
    assert!(nested.contains("apps/web/") && !nested.contains("packages/a/"));
}

#[test]
fn turbo_json_uses_turbo_and_the_dependency_is_unused_without_it() {
    let pkg =
        pretty(json!({ "name": "root", "private": true, "devDependencies": { "turbo": "2" } }));
    let with = vec![
        f("tsconfig.json", &tsconfig()),
        f("package.json", &pkg),
        f(
            "turbo.json",
            &pretty(json!({ "tasks": { "build": { "dependsOn": ["^build"] } } })),
        ),
    ];
    assert_eq!(unused("turbo-yes", &with), Vec::<String>::new());
    let without = vec![f("tsconfig.json", &tsconfig()), f("package.json", &pkg)];
    assert_eq!(
        unused("turbo-no", &without),
        vec!["unused:dependency package.json:5 turbo".to_string()]
    );
    // a turbo.json that is not a turbo config names nothing
    let other = vec![
        f("tsconfig.json", &tsconfig()),
        f("package.json", &pkg),
        f("turbo.json", "{ \"name\": \"x\" }"),
    ];
    assert_eq!(unused("turbo-other", &other).len(), 1);
}

fn framework(name: &str, dependency: &str, entries: &[&str]) -> Vec<String> {
    let mut files = vec![
        f("tsconfig.json", &mono_tsconfig()),
        f(
            "app/package.json",
            &pretty(
                json!({ "name": "site", "private": true, "dependencies": { dependency: "1" } }),
            ),
        ),
    ];
    files.extend(
        entries
            .iter()
            .map(|e| f(&format!("app/{e}"), "export default {};\n")),
    );
    files.push(f("app/src/components/orphan.ts", "export default {};\n"));
    unused(name, &files)
        .into_iter()
        .filter(|x| x.starts_with("unused:file"))
        .collect()
}

#[test]
fn astro_sveltekit_remix_and_cypress_files_are_entries_only_where_the_framework_is_installed() {
    let orphan = vec!["unused:file app/src/components/orphan.ts:1".to_string()];
    for (dependency, entries) in [
        ("astro", &["src/content/config.ts"][..]),
        (
            "@sveltejs/kit",
            &[
                "src/routes/+page.ts",
                "src/routes/api/+server.ts",
                "src/hooks.server.ts",
            ][..],
        ),
        (
            "@remix-run/react",
            &[
                "app/routes/_index.tsx",
                "app/root.tsx",
                "app/entry.client.tsx",
            ][..],
        ),
        (
            "cypress",
            &[
                "cypress/e2e/login.cy.ts",
                "cypress/support/commands.ts",
                "src/button.cy.ts",
            ][..],
        ),
    ] {
        let tag = dependency.replace(['@', '/'], "");
        assert_eq!(
            framework(&format!("fw-{tag}"), dependency, entries),
            orphan,
            "{dependency}"
        );
        // the same files in a package without the framework are dead
        let others = framework(&format!("no-{tag}"), "left-pad", entries);
        assert_eq!(others.len(), entries.len() + 1, "{dependency}: {others:?}");
    }
}

#[test]
fn angular_json_names_entries_polyfills_and_builders() {
    let manifest = pretty(json!({
        "name": "ng", "private": true,
        "dependencies": { "zone.js": "0.14", "left-pad": "1" },
        "devDependencies": { "@angular-devkit/build-angular": "17" }
    }));
    let angular = pretty(json!({
        "projects": { "site": { "architect": {
            "build": { "builder": "@angular-devkit/build-angular:browser", "options": {
                "main": "src/main.ts", "polyfills": ["zone.js"], "assets": ["src/assets/logo.ts"]
            } },
            "test": { "builder": "@angular-devkit/build-angular:karma", "options": { "main": "src/test.ts" } }
        } } }
    }));
    let files = vec![
        f("tsconfig.json", &mono_tsconfig()),
        f("package.json", &manifest),
        f("angular.json", &angular),
        f("src/main.ts", "export const main = 1;\n"),
        f("src/test.ts", "export const test = 1;\n"),
        f("src/assets/logo.ts", "export const logo = 1;\n"),
        f("src/unlisted.ts", "export const unlisted = 1;\n"),
    ];
    assert_eq!(
        unused("angular", &files),
        vec![
            "unused:dependency package.json:6 left-pad".to_string(),
            "unused:file src/unlisted.ts:1".to_string()
        ]
    );
}

#[test]
fn github_workflow_run_commands_use_scripts_files_and_tools() {
    let manifest = pretty(json!({
        "name": "app", "private": true,
        "devDependencies": { "prettier": "3", "left-pad": "1" }
    }));
    let workflow = "name: ci\non: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - run: npx prettier --check .\n      - run: |\n          node ./scripts/seed.ts\n          echo done\n";
    let files = vec![
        f("tsconfig.json", &mono_tsconfig()),
        f("package.json", &manifest),
        f(".github/workflows/ci.yml", workflow),
        f("scripts/seed.ts", "export const seed = 1;\n"),
        f("scripts/other.ts", "export const other = 1;\n"),
    ];
    assert_eq!(
        unused("workflow", &files),
        vec![
            "unused:dependency package.json:6 left-pad".to_string(),
            "unused:file scripts/other.ts:1".to_string()
        ]
    );
    // a "uses:" step names no tool: only run: commands count
    let uses_only = workflow.replace(
        "      - run: npx prettier --check .\n",
        "      - uses: prettier/action@v1\n",
    );
    let files = vec![
        f("tsconfig.json", &mono_tsconfig()),
        f("package.json", &manifest),
        f(".github/workflows/ci.yml", &uses_only),
        f("scripts/seed.ts", "export const seed = 1;\n"),
    ];
    assert!(
        unused("workflow-uses", &files)
            .contains(&"unused:dependency package.json:5 prettier".to_string())
    );
}

fn only(findings: Vec<String>, rule: &str) -> Vec<String> {
    findings
        .into_iter()
        .filter(|x| x.starts_with(rule))
        .collect()
}

#[test]
fn go_embedded_files_are_read_at_run_time_and_unembedded_ones_are_not() {
    let files = vec![
        f("go.mod", "module ex.com/app\n\ngo 1.21\n"),
        f("tsconfig.json", &tsconfig()),
        f("package.json", "{\"name\":\"app\"}"),
        f(
            "pkg/embed.go",
            "package pkg\n\nimport \"embed\"\n\n//go:embed assets all:hidden single.ts\nvar FS embed.FS\n",
        ),
        f("pkg/assets/a.ts", "export const a = 1;\n"),
        f("pkg/assets/nested/b.ts", "export const b = 1;\n"),
        f("pkg/assets/_skipped.ts", "export const s = 1;\n"),
        f("pkg/hidden/_kept.ts", "export const k = 1;\n"),
        f("pkg/single.ts", "export const one = 1;\n"),
        f("pkg/other/c.ts", "export const c = 1;\n"),
        f("cmd/main.go", "package main\n\nfunc main() {}\n"),
    ];
    assert_eq!(
        only(unused("embed", &files), "unused:file"),
        strs(&[
            "unused:file pkg/assets/_skipped.ts:1",
            "unused:file pkg/other/c.ts:1"
        ])
    );
}

#[test]
fn files_a_static_bundler_call_or_worker_names_are_entries_and_computed_ones_are_not() {
    let files = vec![
        f("tsconfig.json", &tsconfig()),
        f(
            "package.json",
            &pretty(json!({ "name": "app", "scripts": { "build": "bun scripts/build.ts" } })),
        ),
        f(
            "scripts/build.ts",
            "import { join } from \"node:path\";\nconst ui = join(import.meta.dir, \"..\", \"ui\");\nawait Bun.build({ entrypoints: [join(ui, \"main.ts\")], target: \"browser\" });\nawait Bun.build({ entrypoints: [process.argv[2]] });\nnew Worker(new URL(\"./job.ts\", import.meta.url));\n",
        ),
        f(
            "scripts/job.ts",
            "import { work } from \"../ui/work\";\nwork();\n",
        ),
        f("ui/main.ts", "import { view } from \"./view\";\nview();\n"),
        f("ui/view.ts", "export const view = () => 1;\n"),
        f("ui/work.ts", "export const work = () => 1;\n"),
        f("ui/computed.ts", "export const lost = 1;\n"),
    ];
    assert_eq!(
        only(unused("bundle", &files), "unused:file"),
        strs(&["unused:file ui/computed.ts:1"])
    );
}

#[test]
fn only_a_recognised_bundler_call_names_entry_files_whatever_its_options() {
    let files = vec![
        f("tsconfig.json", &tsconfig()),
        f(
            "package.json",
            &pretty(json!({ "name": "app", "scripts": { "build": "bun scripts/build.ts" } })),
        ),
        f(
            "scripts/build.ts",
            "import { build } from \"esbuild\";\nawait build({ entryPoints: [\"../ui/plain.ts\"] });\nawait Bun.build({ entrypoints: [\"../ui/external.ts\"], external: [\"x\"] });\nregister({ entrypoints: [\"../ui/stranger.ts\"] });\n",
        ),
        f("ui/plain.ts", "export const a = 1;\n"),
        f("ui/external.ts", "export const b = 1;\n"),
        f("ui/stranger.ts", "export const c = 1;\n"),
    ];
    assert_eq!(
        only(unused("recognised", &files), "unused:file"),
        strs(&["unused:file ui/stranger.ts:1"])
    );
}

#[test]
fn a_dependency_provided_through_a_locked_peer_or_a_locked_bin_is_used() {
    let lock = r#"{ "lockfileVersion": 1, "packages": {
      "typescript": ["typescript@5.0.0", "", { "bin": { "tsc": "bin/tsc" } }, "x"],
      "ui-lib": ["ui-lib@1.0.0", "", { "peerDependencies": { "styles-peer": "*" } }, "x"] } }"#;
    let manifest = f(
        "package.json",
        &pretty(
            json!({ "name": "app", "scripts": { "typecheck": "tsc --noEmit", "ui": "ui-lib" },
            "devDependencies": { "typescript": "5", "styles-peer": "1", "ui-lib": "1", "stray": "1" } }),
        ),
    );
    let mut files = with(&base(), vec![manifest]);
    files.retain(|(p, _)| !p.starts_with("node_modules/"));
    let names = |files: &Files| -> Vec<String> {
        only(unused("lock", files), "unused:dependency")
            .iter()
            .map(|x| x.rsplit(' ').next().unwrap().to_string())
            .collect()
    };
    // the script runs tsc, the bin of typescript, and a locked package asks the project to install styles-peer; stray
    // is named nowhere
    assert_eq!(names(&with(&files, vec![f("bun.lock", lock)])), ["stray"]);
    // without a lockfile neither is known: tsc is not the name of its package and the peer is just an unused dependency
    assert_eq!(names(&files), ["stray", "typescript", "styles-peer"]);
}

fn go_module() -> Files {
    vec![
        f("go.mod", "module ex.com/app\n\ngo 1.21\n"),
        f("cmd/main.go", "package main\n\nfunc main() {}\n"),
        f(
            "lib/lib.go",
            "package lib\n\nfunc Internal() int { return 1 }\nfunc Tested() int { return 2 }\nfunc Dead() int { return 3 }\nfunc Caller() int { return Internal() }\n",
        ),
        f(
            "lib/lib_test.go",
            "package lib\n\nimport \"testing\"\n\nfunc TestIt(t *testing.T) { _ = Tested() }\n",
        ),
    ]
}

#[test]
fn go_exports_report_whether_the_package_or_only_its_tests_use_them() {
    let root = workspace("goviz", &go_module());
    let (ws, store) = indexed(root.str());
    let graph = CallGraph::new(&store);
    let mut seen: Vec<String> = run_checks(&ws, &store, &ws.root, &graph, None)
        .unwrap()
        .into_iter()
        .filter(|x| x.rule_id == "unused:export")
        .map(|x| {
            format!(
                "{}:{} {}",
                x.location.file,
                x.location.start_line,
                at(&x.evidence, &["visibility"]).as_str().unwrap()
            )
        })
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            "lib/lib.go:3 package-internal",
            "lib/lib.go:4 test-only",
            "lib/lib.go:5 unreferenced",
            "lib/lib.go:6 unreferenced"
        ]
    );
}

#[test]
fn a_go_export_used_through_an_alias_or_a_callback_is_used_and_an_unreferenced_one_is_not() {
    let mut files = go_module();
    files.extend(vec![
        f(
            "cmd/main.go",
            "package main\n\nimport l \"ex.com/app/lib\"\n\nfunc run(f func() int) int { return f() }\n\nfunc main() { _ = run(l.Internal) }\n",
        ),
    ]);
    // Internal is passed as a value through an alias import; Dead is referenced nowhere
    let got = only(unused("goalias", &files), "unused:export");
    assert!(!got.iter().any(|x| x.ends_with("lib/lib.go:3")), "{got:?}");
    assert!(
        got.contains(&"unused:export lib/lib.go:5".to_string()),
        "{got:?}"
    );
}

#[test]
fn a_same_named_method_of_another_type_keeps_an_unresolved_name_mention_conservative() {
    let mut files = go_module();
    files.extend(vec![
        f(
            "cmd/main.go",
            "package main\n\ntype other struct{}\n\nfunc (other) Dead() int { return 0 }\n\nfunc main() { _ = other{}.Dead() }\n",
        ),
    ]);
    // the name Dead is mentioned in another package: the finding is withheld, not guessed (it stays silent until the
    // resolver binds the mention to its own type)
    let got = only(unused("golookalike", &files), "unused:export");
    assert!(
        !got.contains(&"unused:export lib/lib.go:5".to_string()),
        "{got:?}"
    );
    assert!(
        got.contains(&"unused:export lib/lib.go:6".to_string()),
        "{got:?}"
    );
}
