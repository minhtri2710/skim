# skim

Local code intelligence for coding agents and CI. skim indexes a repository into an SQLite fact graph
(`.skim/skim.db`: symbols, calls, imports, side effects, entry points, services) and answers questions
from it as a CLI and as an MCP server. Every fact carries its provenance (how it was derived and with
what confidence). The index updates incrementally before every read. Nothing leaves the machine except
`skim audit` and System-1 questions you name per command with `--system1`.

## What it combines

One tool and one index cover work that is usually spread over several tools:

- Code navigation (symbol search, outline, show, callers/callees, call paths, references, context), like an LSP-backed agent toolkit.
- A ranked repo map (`map`): files ordered by PageRank over references toward your focus or your uncommitted changes, with their key signatures, within a token budget.
- Program slices and side-effect maps: which I/O a handler causes, and which entry points reach a function.
- Blast radius of a change (`blast`, `review`): SAFE, WATCH or BREAKING against a git base, and what the change lost, moved or left unclear.
- Architecture rules (forbidden imports, layers, cycles, allow-lists, reachability), at parity with dependency-cruiser.
- Unused code (knip-style): files no entry file reaches, exports no other file uses (type-only uses count), package.json dependencies nothing imports or runs, class members and enum members nothing references. Monorepos are read statically: workspace packages from `package.json` `workspaces` and `pnpm-workspace.yaml` (an import of one counts as using the dependency), `turbo.json`, `angular.json`, the `run:` steps of GitHub Actions workflows, and the route and config conventions of Astro, SvelteKit, Remix and Cypress. Nothing is executed.
- Package hygiene: undeclared, dev-in-prod, deprecated and untyped dependencies.
- Source-to-sink taint analysis (SQL, shell, eval, paths, redirects, SSRF, XSS, deserialization), like a SAST scanner.
- Structural pattern rules (code snippets with metavariables, like Semgrep or ast-grep) and a built-in pack: hard-coded JWT secrets, disabled TLS verification, weak password hashes, predictable tokens, SQL built from strings, shell subprocesses.
- Secret scanning (provider keys, private keys, JWTs, high-entropy credentials, committed `.env`).
- IaC checks for Dockerfile, docker-compose, Kubernetes and Terraform (heuristic).
- Known vulnerabilities of locked packages from OSV, with reachability.
- Idempotency checks for retryable webhooks and queue consumers.
- Cross-service links over HTTP routes and queue topics, with service-level rules.
- Risk ranking, CODEOWNERS/blame ownership, triage, SARIF and a CI gate.
- A self-contained HTML report.

## Compared with

What skim covers from each tool it draws on, what it still lacks, and what it leaves out on purpose.
Measured results against semgrep, dependency-cruiser, knip, codegraph and srcwalk, including where skim loses: [docs/benchmark.md](docs/benchmark.md).

| Tool | skim covers | skim lacks | Left out on purpose |
| --- | --- | --- | --- |
| coderadius | side-effect slices (`slice --forward --effects`), provenance on every fact, Merkle-hashed incremental index, `blast` (exit 0/1/2), MCP (`mcp`), HTTP calls linked to routes and OpenAPI across services, Backstage `catalog-info.yaml` owners and APIs, projects in other repositories via `skim.workspace.yaml` | a dashboard UI | LLM semantic extraction: every fact is derived from code, types or declarations |
| codegraph | symbol and call graph with interface dispatch (`query callers\|callees`, `refs`), `context` for agents, `watch` and `mcp --watch`, `install` for seven agents, one binary (`cargo build --release`) | about 35 languages (skim: TS/JS plus 16 with tree-sitter), fewer framework route detectors | |
| dependency-cruiser | `forbidden` (with `couldNotResolve`, `moreThanOneDependencyType` and `from.orphan`), `layers`, `noCircular`, `allowed`, `reachable`, `deprecated`, `undeclared`, `devInProd`, `typesMissing`, every dependency type including `aliased`, `npm-bundled`, `npm-unknown` and `exotic-require`, `graph --format dot\|mermaid\|json`, `report` | dependency types beyond local/unknown for languages other than TS/JS | |
| semgrep | taint rules `taint:*` (8 built-in, TS/JS, Python, Go, Java, Rust, C#, Kotlin, Ruby, PHP, Swift, Scala, Dart, C/C++), structural `patterns` with metavariables, `any`/`all`/`not`, `inside`/`notInside` and `where`, the `pattern:builtin/*` pack, `secrets:*`, `check --format sarif` | 30+ languages; patterns cover 18 languages, not Perl, CSS or SQL | autofix (skim never edits source); registry scale (skim ships a curated pack of 14 rules) |
| cubic | per-invocation System-1 verdicts beside findings (`check --system1`), `triage`, `review`, `ci` | | production-log analysis and auto-fix pull requests (a hosted service) |
| DefinitelyTyped | installed `@types/*` declarations attribute calls and effects to their package; `typesMissing` flags packages without types | | fetching declarations that are not installed (no network) |
| srcwalk | one target syntax (`file:symbol`, `file:line`, ranges), `--budget`, evidence packets with confidence, caveats and `Next:`, `outline`, `show`, `discover --in code\|comments\|strings`, `context` flow maps, `review --staged` with untracked files, `overview`, `guide`, one binary | answers without an index (skim indexes first, incrementally) | |
| Serena | navigation through local language servers (`lsp.enabled`: Python, Go, Java, Rust, C#) | | symbol-level editing |
| knip | `unusedFile`, `unusedExport` (TS/JS, Go across packages, Python across files), `unusedDependency` (TS/JS; files also Python), `unusedClassMember` (TS/JS; non-public members in Python, Java, C#, Kotlin), `unusedEnumMember` (TS), default entry files for Next.js `app/` and `pages/`, Astro, SvelteKit, Remix and Cypress (when installed), middleware, config and rc files, Storybook and migrations; workspace packages (`workspaces`, `pnpm-workspace.yaml`), `turbo.json`, `angular.json` and GitHub Actions `run:` steps; entries and plugin packages read statically from tool configs (Jest, Vitest, Vite, webpack, Rollup, Playwright, Babel, PostCSS, ESLint, Prettier, tsconfig, Nx) with shorthands like `plugin:react/...` or `@nx` expanded | knip's other framework plugins; configs that compute paths at runtime (skim never runs a config) | |
| ast-grep | structural `patterns` (as for semgrep) | | rewrites |
| aider | `map`: files ranked by PageRank over references toward a focus or the working-tree changes, within a token budget | | chat and editing |

## Install

Requires a Rust toolchain (edition 2024). skim is one native binary; the grammars and TypeScript libraries are embedded, and nothing runs at install or run time besides it.

```sh
cargo build --release --locked      # target/release/skim
cargo install --path crates/skim --locked   # or put `skim` on PATH
skim install        # register the MCP server with your coding agents (see below)
```

Checks: `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`. The benchmark harness in `bench/` is separate TypeScript tooling run with Bun and is not needed to build or run skim; three reference-comparison tests read `node_modules` (linked from `bench/node_modules` after `bun install` in `bench/`).

## Languages

| Language | Depth | What you get |
| --- | --- | --- |
| TypeScript, JavaScript | types (TypeScript compiler, per tsconfig) | exact calls and references, statement slices, flow maps, cross-function taint per object property, through callbacks (`map`, `forEach`, `filter`, `find`, `reduce`, `then`, `catch`, ...) and per branch (`if`, `switch`, loops with `break`/`continue`), unused files and exports |
| Python, Go, Java | scope + declared types (tree-sitter), optional LSP | calls resolved through scopes and declared or inferred types (provenance scope: 0.85 typed, 0.75 inherited, 0.7 interface dispatch, 0.6 single bare-name candidate; ambiguous calls stay unresolved), references, side effects, entry points, statement slices, flow maps, taint across calls along scope or lsp edges of confidence 0.75 or more and per object field; Python also unused files, Go and Python unused exports |
| C#, Rust | scope + declared types (tree-sitter), optional LSP | symbols, imports, calls resolved as above, references, statement slices, flow maps, taint across calls and per object field |
| Kotlin, Ruby, PHP, Swift, Scala, Dart, C/C++ | syntax (tree-sitter) with scopes | symbols, imports, calls resolved as above (C/C++: a local `#include` brings in what its header and the source file beside it define), references, statement slices, flow maps, taint across calls and per object field |
| Bash, Elixir, Lua | syntax (tree-sitter) with scopes | symbols, imports, calls resolved through scopes and the types the code declares, references, statement slices, flow maps, taint across calls (Lua: a module-level table is a class, `require("a.b")` resolves to `a/b.lua` or `a/b/init.lua`, calls through a required module resolve to the table its file returns) |
| SQL (`.sql` files) | statements (sqlparser-rs, generic to Oracle dialects) | tables and views as symbols with their primary and unique keys (CREATE TABLE, CREATE UNIQUE INDEX, ALTER TABLE), the tables each statement reads and writes through joins, aliases, subqueries and CTEs; a statement no dialect parses is an `unparsed` effect |
| Other recognized languages (Perl, CSS) | file only | language and hash |

With `lsp.enabled`, calls the scope resolver leaves unresolved or below 0.85 in Python, Go, Java, Rust and
C# are asked of a local language server (pyright-langserver, gopls, jdtls, rust-analyzer, csharp-ls by
default) and its answers become `lsp` edges of confidence 0.95, cached in `.skim/lsp-cache.json`. A
server that is missing or fails leaves the scope edges as they are and says so in the index report.

Built-in side effects and entry points: TS/JS (pg, mysql2, Prisma, TypeORM, Mongoose, knex, drizzle,
Redis, Kafka, AMQP, BullMQ, AWS SDK, fetch/axios/undici, node:fs, child_process; Express, Fastify, Koa,
Hono, Next.js routes, NestJS controllers and message handlers), Python (requests/httpx, DB-API, SQLAlchemy,
Django ORM, boto3, kafka, celery; Flask, FastAPI, Django urls, celery tasks), Go (net/http, database/sql, os/exec,
sarama/kafka-go; gin, echo, chi) and Java (Spring JdbcTemplate, RestTemplate, WebClient, KafkaTemplate;
`@*Mapping`, `@KafkaListener`, `@RabbitListener`), Ruby (Rails routes, ActiveRecord, Sidekiq `perform_async`),
PHP (Laravel `Route::*`, `DB::*`, Eloquent), C# (ASP.NET `[Http*]`/`[Route]`, `MapGet`..., `SaveChanges`,
`HttpClient`), Rust (axum `.route`, actix-web `#[get]`..., reqwest, `sqlx::query`) and Kotlin (Ktor routing,
Exposed, JDBC). Add your own with `effects` and `entryPoints`.

SQL text passed to a database call is parsed the same way, never executed: one effect per table each
statement reads or writes. A table that is a run-time value (a template placeholder, a concatenated
variable) keeps its operation with target `?`; text built at run time that no dialect parses is a
`dynamic` effect, static text that none parses is `unparsed`. Each read or write of a table a `.sql`
file declares is a `uses-table` edge, so `callers` of a table list the code that touches it (a name
declared in several schemas links each, at a share of the confidence). The idempotency rule counts an
INSERT that binds a declared primary or unique key from the delivery as guarded.

Grammars compiled into the binary: the tree-sitter runtime 0.25.10 and the crates tree-sitter-python,
-go, -java, -rust, -ruby, -php, -bash, -lua 0.4.1 and -scala 0.24.0 (all MIT), plus tree-sitter-cpp 0.23.4
(C and C++), -c-sharp 0.24.0, -dart 0.3.0, -kotlin-ng 1.1.0 and -swift 0.7.4 (all MIT) and -elixir 0.3.5
(Apache-2.0), all from crates.io.

SQL parser compiled into the binary: the `sqlparser` crate 0.64.0 (Apache-2.0), Apache DataFusion
sqlparser-rs. Its notice: "Apache DataFusion sqlparser-rs. Copyright 2024-2026 The Apache Software
Foundation. This product includes software developed at The Apache Software Foundation
(http://www.apache.org/)." The Apache License 2.0 is at https://www.apache.org/licenses/LICENSE-2.0.

## Commands

```text
skim index [path]                                  index incrementally (changed files and their dependents)
skim explore [query] [--scope p] [--depth brief|deep] [--budget n]
                                                   start here: brief of the repo, a directory or a file;
                                                   a target or unique name: its context; text: matches
                                                   with the best ones' callers, callees and effects
                                                   (a description also gets the repo map; data.route)
skim query symbol <text> [--limit n]               find symbols
skim query callers|callees <target> [--depth n]    transitive callers or callees, across services
skim query path <from> <to>                        shortest call path
skim outline <file>                                symbols, markdown headings or yaml/json keys of a file
skim show <target>[,<target>...]                   numbered lines of files, ranges, symbols, sections, keys
skim discover <query> [--in code|comments|strings|all] [--regex] [--scope dir] [--embed ollama|openai]
                                                   symbols, then paths, then text lines; --embed also ranks
                                                   symbols by meaning (sends the query)
skim embed ollama|openai [--dry-run] [--max-requests n] [--max-tokens n]
                                                   send the redacted text of new or changed symbols to an
                                                   embedding endpoint, keep int8 vectors in .skim/vectors.db
skim deps <file>                                   imports, external modules and dependents
skim overview [--scope dir]                        languages, directories, entry points, hubs, effects
skim compare <a> <b>                               two targets side by side
skim contract <target>                             signature, entry points, effects, callers, calls, tests,
                                                   impact and what is unknown, from indexed facts
skim surface [--scope dir]                         per service: routes served/declared/called, topics, tables,
                                                   entry points and what is unknown
skim context <target> [--brief]                    source, flow map, callers, callees and effects; --brief:
                                                   guards, link confidence, effects, tests, peers, impact
                                                   and unknowns before a change, under one budget
skim refs <target> [--kind call|read|write|type|import|all]
                                                   every reference to a symbol, grouped by file
skim map [--focus target,...] [--budget n]         files ranked by PageRank toward the focus (else the
                                                   working-tree changes), with top signatures
skim graph [--level symbol|module|project] [--format dot|mermaid|json] [--focus t] [--depth n]
skim slice <target> --forward [--effects]          call paths from the target to side effects
skim slice <target> --backward                     callers up to entry points
skim slice <file>:<line> --intra                   statement slice of the calls on a line
skim blast [--base ref] [--head ref]               exit 0 SAFE, 1 WATCH, 2 BREAKING, 3 failure
skim review [--staged|--all]                       changed symbols, blast radius, findings introduced/resolved,
                                                   architecture drift as advice (never the exit code)
skim check [--format text|json|markdown|sarif] [--rule id] [--new-since ref] [--all]
           [--owner o] [--min-risk n] [--system1 p [--dry-run]]
                                                   exit 0 no open error finding, 1 open errors, 3 failure
skim triage <id-prefix> <status> [--note text] [--by name]
skim reproduce <id-prefix> [--out path]            fingerprint a finding (hashes only, no source or secret)
skim reproduce --verify <path>                     reproduced (0), different, gone or inconclusive (1), drift
skim terms                                         domain terms declared in .skim-rules.yaml
skim telemetry [status|on|off|clear]               local usage records you opt into (off by default, never sent)
skim radar [outliers|peers|hygiene|complexity] [--scope dir] [--goal text [--limit n]] [--system1 p [--dry-run]]
                                                   peer differences (statistical, never findings or gates)
skim radar siblings <target> [--scope dir]         peers diverging from a confirmed exemplar (never findings or gates)
skim radar change [--base ref] [--head ref] [--scope dir] [--system1 p [--dry-run]]
                                                   design-review candidates of one change (never findings or gates)
skim audit [--refresh]                             OSV advisories for locked packages (network)
skim ci [--base ref] [--sarif path]                blast + check --new-since base, for pull requests
skim report [--out path] [--base ref]              one offline HTML page (default .skim/report.html)
skim export --format scip [--out path]              the index as a SCIP file (default .skim/index.scip)
skim watch [--interval ms]                         keep the index current via FS events + periodic reconcile
skim mcp [--watch] [--interval ms]                 stdio MCP server
skim install|uninstall [--target t,...] [--global] [--dry-run]
skim guide                                         which command answers which question
```

Targets are `<relpath>:<qualifiedName>` (`src/db.ts:saveOrder`, `src/a.ts:Class.method`,
`src/routes/orders.ts:callback@9`), `<relpath>:<line>` or `<relpath>:<start>-<end>`. Every command and MCP tool
also takes a shorter form when it names exactly one symbol: a file (its module), a name or qualified name
(`saveOrder`, `Calc.add`) or `<relpath>:<name>`. When several symbols match (overloads such as `Calc.add` and
`Calc.add@8`, or one name in two files), nothing is chosen: the error lists each canonical target with its kind,
lines and signature. `skim <command> --help` prints one command's help; a usage error, such as an option the
command does not take, prints that help, and an unknown command the closest name and the command list. Global options:
`--root <dir>`, `--json` (`{ title, confidence, caveats, next, citations, claims, data }`) and `--budget <tokens>`
(at least 50, counted as UTF-16 units / 4 of all stdout; `--json` prints compact when indented it would not fit)
to compact text and JSON output, keeping guards, "none" answers, claim statuses and path steps first and saying
"insufficient" when the budget cannot hold them. The JSON data keeps whole the elements of the lines kept (a hit with
its path and routes, a slice entry, a flow node) and counts the rest in `omitted: [{at, items}]`; when not even that
fits, data and claims are withheld with an "insufficient" caveat. `skim guide` prints the full question-to-command map that agents use.

## Workspaces

Without `skim.workspace.yaml`, the root is one project. With it, every path is `<project>/<path>`:

```yaml
projects:
  - { name: orders, path: services/orders }
  - { name: payments, path: services/payments }
services:                       # hosts each service is reached at, for linking outbound HTTP calls
  payments: [payments.internal]
```

Files are git-tracked plus untracked-but-not-ignored files (a directory walk outside git), minus
`exclude`. Services are workspace projects and directories with `package.json`, `go.mod` or
`pyproject.toml`. Outbound HTTP calls link to routes (in code and `openapi*.yaml`) by method and path,
and publishers link to consumers by topic.

## .skim-rules.yaml

All keys are optional. Paths are regular expressions over workspace paths. Severity is `error`,
`warning` or `note`. Without the file, the defaults below apply.

```yaml
exclude: ["^test/fixtures/"]            # neither indexed nor scanned
testFiles: "(^|/)(test|tests|__tests__|spec)/|\\.(test|spec)\\.[cm]?[jt]sx?$|(^|/)(test_[^/]*|[^/]*_test|conftest)\\.py$"   # default shown

# Architecture
forbidden:                              # an import that must not exist
  - name: ui-not-to-db
    severity: error
    comment: UI goes through the API
    from: { path: "^src/ui/" }
    to: { path: "^src/db\\.ts$" }       # or { package: "^pg$" }
  - name: no-cross-feature              # $1..$9 in to.path/to.pathNot are from.path's groups
    from: { path: "^src/features/([^/]+)/" }
    to: { path: "^src/features/", pathNot: "^src/features/$1/" }
  - name: no-dev-deps
    from: { path: "^src/", pathNot: "\\.test\\.ts$" }
    to: { dependencyTypes: [npm-dev], dependencyTypesNot: [type-only] }
  - name: no-cycle-through-index        # only imports that close a cycle passing a module matching via
    from: { path: "^src/" }
    to: { circular: true, via: "/index\\.ts$" }   # or viaNot
  - name: resolvable
    from: { path: "^src/" }
    to: { couldNotResolve: true }       # or moreThanOneDependencyType: true
  - name: no-orphans                    # TS/JS and Python files with no imports and no importers; takes no to
    from: { orphan: true, pathNot: "\\.d\\.ts$" }
exoticRequireStrings: [want]            # require-like functions whose string argument is an import
layers:                                 # top to bottom: a lower layer must not import a higher one
  - { name: ui, path: "^src/ui/" }
  - { name: api, path: "^src/routes/" }
  - { name: domain, path: "^src/domain/" }
layerSeverity: error
noCircular: { severity: warning }       # every import cycle, type-only imports included; null turns it off
                                        # evidence: the shortest cycle through each member, the imports most cycles share
entries: ["^scripts/"]                  # extra entry files for the unused rules, on top of package.json
                                        # main/exports/bin/scripts, pyproject scripts, entry points, tests,
                                        # index/main/cli/server/app, *.config.* and *.setup.*, rc files,
                                        # Next.js app/ and pages/, Astro, SvelteKit, Remix and Cypress files (when
                                        # the package depends on them), angular.json and GitHub Actions run: steps,
                                        # middleware, instrumentation, stories,
                                        # .storybook/, Prisma seeds, migrations/seeders/seeds directories,
                                        # Python __main__ guards, alembic and Django migrations
unusedFile: { severity: warning }       # TS/JS and Python files no entry file reaches through imports
unusedExport: { severity: warning }     # TS/JS exports no other file uses, Go exports no other package
                                        # uses, public Python names no other file uses; null turns a rule off
unusedDependency: { severity: warning } # dependencies no file imports, no script runs, no config names
unusedClassMember: { severity: warning } # methods and properties nothing references (see below)
unusedEnumMember: { severity: warning }  # TS enum members nothing references
allowed:                                # when present, every import must match one of these
  - { from: { path: "^src/" }, to: { package: "^(zod|pg)$" } }
allowedSeverity: warning
reachable:                              # no transitive import path from -> to
  - { name: domain-pure, from: { path: "^src/domain/" }, to: { path: "^src/db/" }, allowed: false }
  - { name: no-db-via-repo, from: { path: "^src/api/" }, to: { path: "^src/db/", via: "^src/repo/" }, allowed: false }
```

Conditions, as in dependency-cruiser. `from` takes `path` and `pathNot`; `to` takes `path`, `pathNot`,
`package` (whole package name), `dependencyTypes` (the import has one of them) and `dependencyTypesNot`
(it has none), `couldNotResolve` (true: the import resolves to neither a project file nor a package) and
`moreThanOneDependencyType` (true: the nearest package.json declares the package in more than one of
`dependencies`, `devDependencies`, `optionalDependencies` and `peerDependencies`); every condition set must
hold. An external package passes `pathNot` and fails `path`. A `forbidden` rule with `from.orphan: true`
flags files instead of imports and takes no `to`.
`reachable.to` takes `path`, `pathNot`, `via` and `viaNot`: the chain must pass through a module matching
`via`, and no module on it may match `viaNot` (the end points do not count). `forbidden` with
`to.circular: true` flags an import only when its target leads back to the importer; `via`/`viaNot` then
apply to the rest of the cycle. Findings name the dependency types, and for chains and cycles the whole path.

Dependency types are set once per import edge at extraction:

| Type | Meaning |
| --- | --- |
| `local` | a project file |
| `aliased` | with `local`: a project file reached through a bare specifier (tsconfig `paths`, package.json `imports` such as `#internal/x`) |
| `npm`, `npm-dev`, `npm-optional`, `npm-peer` | the field of the nearest package.json that declares the package (several when it is in several) |
| `npm-bundled` | listed in that package.json's `bundleDependencies` (or `bundledDependencies`; `true` bundles every dependency) |
| `npm-no-pkg` | a package the nearest package.json does not declare |
| `npm-unknown` | a package imported from a file with no package.json above it |
| `core` | `node:`, `bun:` and Node built-in modules |
| `type-only` | `import type`, `export type`, `import("x")` types, or an import whose names are all used only as types |
| `dynamic-import` | `import("x")` |
| `exotic-require` | a call of an `exoticRequireStrings` function, such as `want("./x")` |
| `unknown` | unresolved; imports of other languages are `local` or `unknown` |

```yaml

# Packages (on by default; null turns one off)
deprecated: { severity: warning }       # installed package.json marked deprecated
undeclared: { severity: error }         # import missing from the nearest package.json
devInProd: { severity: error }          # non-test code importing a devDependency
typesMissing: { severity: note }        # no bundled types and no @types package

# Retryable entry points
idempotency:
  enabled: true
  severity: error
  extraGuards: ["isDuplicate"]          # project dedupe helpers on the path to a write

# Your own side effects and entry points (applied before the built-in catalog)
effects:
  - { language: python, module: "^mylib\\.db$", member: "^save$", kind: db-write, operation: insert, idempotent: false }
entryPoints:
  - { language: typescript, pattern: decorator, name: "^OnJob$", kind: queue, retryable: true }

# Taint (built-in rules: sql-injection, command-injection, code-injection, path-traversal,
# open-redirect, ssrf, xss, deserialization). A built-in id extends that rule.
taintEnabled: true
taint:
  - id: audit-log
    severity: warning
    sources: [{ pattern: "^readTicket$" }]
    sinks: [{ pattern: "^audit$", arg: 0 }]
    sanitizers: [{ pattern: "^cleanTicket$" }]

# Structural patterns (findings pattern:<id>). A pattern is code in the rule's language: $X binds one
# node, $$$X any number (arguments, statements), $_ anything. any/all/not combine snippets; inside and
# notInside constrain the context; where checks a bound node's text (regex) or inferred type (type);
# redact hides bound secrets. TS/JS match the compiler tree, other languages the tree-sitter tree.
# Languages: typescript, javascript, python, go, java, rust, ruby, php, csharp, cpp, c, bash, kotlin,
# swift, scala, dart, elixir, lua. A "$name" or "#{x}" interpolation in target code is code, never a
# metavariable; in a pattern, "$X" inside a string is a literal metavariable (any string literal).
builtinPatterns: true                   # the pattern:builtin/* pack
patterns:
  - id: no-console-in-api
    language: typescript
    severity: warning
    message: "console.$M in an API handler: use the logger"
    pattern: console.$M($$$ARGS)
    inside: "router.$VERB($PATH, $$$H)"
    where: { M: { regex: "^(log|debug)$" } }

# Language servers (off by default; local processes only)
lsp:
  enabled: false
  servers: { go: { command: ["gopls"] } }   # overrides the default command per language
  timeoutMs: 10000
  concurrency: 4

# Scanners
secrets: { enabled: true, severity: error, allow: ["^EXAMPLE"] }   # allow: regexes over values to ignore
iac: { enabled: true }

# Cross-service rules (need two or more services)
sharedDatabase: { severity: warning }   # a table written by two services
unownedService: { severity: warning }   # no CODEOWNERS entry covers the service
deprecatedApi: { severity: warning }    # a call to a route its OpenAPI marks deprecated
unmatchedRoute: { severity: error }     # a call to a known service that serves no matching route
orphanTopic: { severity: note }         # published and never consumed, or the reverse
openapiDrift: { severity: warning }     # declared operations no code route serves, code routes no document declares
                                        # (services with both only; a near match is a note naming the candidate)
serviceBoundary: { allow: ["^shared/"] } # off unless set: imports of another service's files (warning)

```

Matchers in `effects` and `taint`: `pattern` is a regex over the access chain or callee
(`req\\.query\\..*`, `subprocess\\.run`); `module` and `member` match the package a call resolves to
and the called name. `kind` is one of the effect kinds (`http-out`, `db-read`, `db-write`, `queue-publish`,
`queue-consume`, `fs-read`, `fs-write`, `process`). Entry point kinds are `http`, `webhook`, `queue`, `cron`
and `cli`. Decorator entry points are read for TypeScript, JavaScript, Python and Java.

## Findings, risk and triage

`skim check` lists open findings sorted by risk 0-100: severity weight x reachability from an entry
point (1, else 0.5) x confidence. Each finding has an owner from CODEOWNERS (last match wins), else
the top `git blame` author. `--owner` and `--min-risk` filter, and `--new-since <ref>` keeps only findings
absent at that ref.

`skim triage <id-prefix> false-positive|accepted-risk|wont-fix|fixed --note "why"` writes
`.skim-triage.yaml`; commit it. Triaged findings are hidden and no longer fail the exit code.
`check --all` shows them. Status `open` removes the entry.

## Radar

`skim radar` compares peers: handlers of one entry-point kind in one project and language, overrides of one
method, a package's exports of one contract (TS/JS entry modules, Go packages, Python `__init__.py` and `__all__`),
or the commands a bin switch, Commander (`.command`, and `.addCommand` of a command built in the same file), yargs or a
map indexed by the command line binds. Test files and generated files are excluded. Functions that differ only in their
name, comments or layout (except a line break that ends a statement) have one body and count as one voter. With at
least 5 distinct members, it reports members that break what 80% of their peers do:
- lead with a call (`missing-leading-call`, `late-leading-call`);
- pass an option to a shared callee (`call-option`: Python keywords, TS/JS object keys, Go struct-literal fields and
  functional options);
- guard a shared call with a condition (`guard`);
- make a call or reach an effect kind.

Each candidate has its support k of n, counterexamples, confidence and the source lines of the member and of a
peer. Candidates on edges below 0.85 confidence are hypotheses. The views are `peers` (groups and norms),
`hygiene` (functions with one body apart from name, comments and layout) and `complexity` (cyclomatic, cognitive and nesting depth of function symbols in TS/JS,
Python, Go, Java, Rust, Ruby, PHP, C#, C/C++, Bash, Kotlin, Swift, Scala, Dart, Elixir and Lua; a function without a
measurable body is counted apart, never as 0). Go options are read only when the call, or a local built in
straight-line code before it, shows them; otherwise they are unknown, with the reason (for one, a Go option function that
uses a package constant, another package or a method is not compared). In any language, an argument that
was not read never counts as a missing option, and every call of the callee in a function counts: when only some pass an
option, it is reported as not compared. In rare Go forms Radar can still wrongly report an option as missing (see
docs/specs/b-outliers.md). Unsupported cases are listed as omissions. Radar results are
statistical anomalies: `skim check`, its gates and exit codes never use them. `radar.expected` in
`.skim-rules.yaml` marks intended exceptions with a note.

`skim radar siblings src/server.ts:create` propagates from an exemplar you confirmed. It compares the peers the facts
relate to it: the other members of each peer group it is in (entry points, overrides, package exports, commands) and
the symbols wrapped by a decorator the project defines. It reports the peers that lack or break one of its verified properties: a call, the call it leads with,
a guard or option of a call, the wrapper, or an effect it reaches. Each divergence has its status. A missing call or
effect is inconclusive when the sibling's unresolved calls may reach it, and those calls are listed with their lines.
Each diverging sibling's verified source is shown with the lines it rests on. Siblings that keep every property are
listed; those with no divergence but a property that could not be read are listed apart, with what was not compared
(JSON `partlyCompared`). They are hypotheses, never findings or gates.

`skim radar --goal "missing authorization check"` ranks one view's candidates by a goal, offline. A candidate is
ranked only when a goal word is in its claim (the call, option or effect it is about) or in its member (name,
signature, doc), and only when an indexed entry point reaches the member within 3 callers; in a project with no
entry point indexed (a library), an exported symbol that is or reaches the member counts instead. The order is the number
of such words, then BM25 over the claim, the member, the context (kind, group, entry points) and the rest (paths,
peer lines) plus the member's call-graph prior, then radar's own order. Every line keeps its radar position. Matches
only in a kind, path, group or peer line are listed as incidental, and direct matches no entry point reaches are
listed apart: neither is ranked. `--limit` (10, at most 50) bounds what is shown. The caveats name the goal words
used (at most 32), the scope, how many matched and ties. The cost is a fixed number of full-text queries per goal
word. With `--system1`, the shown ranked candidates are asked whether they bear on the goal, and the answered ones
are reordered by P(relevant), with the static rank beside each.

`skim radar change --base main --head HEAD` reviews the design of one change. It reads the diff, the base and head
indexes, the blast radius, renames and at most 20 commit subjects, and lists candidates of eight checks. It judges the
net change from base to head, not each commit: a state introduced and undone inside the range is not seen, and commit
subjects are context only:
- `change_shape`: two or more changed callers of an unchanged symbol have an added line with a guard word near their call to it; whether it guards the call, or only moved, is not known;
- `unneeded_compat_shim`: a moved symbol re-exported from its old file, a symbol newly marked deprecated, or an added line that names a deprecation (what it deprecates, if anything, is not known);
- `gratuitous_schema_version_bump`: a schema or format version raised with no table, migration, schema file or DDL change;
- `half_migrated_intermediate_state`: a new `fooV2` or `newFoo` beside a `foo` that stays;
- `accommodation_layer_workaround`: callers rerouted through a new wrapper of an unchanged symbol;
- `unchosen_guarantee_bloat`: new retry, cache, queue, idempotency, lock, breaker or rate-limit machinery the project did not choose;
- `over_abstraction_ceremony`: a new interface or trait with at most one implementation, or a factory with one product;
- `silent_fallback_or_swallowed_error`: added lines that drop an error or return a default from a handler.

Each candidate carries its facts (implementations, call sites, versions...), the lines of the change, the project
context and why it is uncertain. They are hypotheses, never findings or gates. `radar.change` in
`.skim-rules.yaml` gives the context: `stage: prelaunch|published`, the chosen `guarantees`, and `expected`
entries (check, target regex, note) listed apart. Every git process skim runs runs no hook, fsmonitor, filter, textconv
or external diff the repository configures, diffs never rewrite the repository's index, and refs are never read as
options. With
`--system1`, each candidate is asked its check's question (a choice for `over_abstraction_ceremony`, skipped for
`jev`), cached per candidate like radar's.

## Audit (network)

`skim audit` reads package-lock, bun.lock, yarn.lock, pnpm-lock, requirements.txt, poetry.lock, go.sum,
Cargo.lock and Gemfile.lock. It asks OSV (`SKIM_OSV_URL` overrides the endpoint) which pinned versions
have advisories, and reports fixed versions and whether entry points reach a module that imports the
package. Results are cached in `.skim/osv`. After that, `skim check` reports them as `vuln:<id>` offline.
This is the only command that uses the network by default.

## System-1 (explicit, per command)

skim is static and offline. A model is asked only when the command line names a provider with
`--system1 jev|subq|openai`, for that invocation only. The repository cannot enable it, choose the endpoint, or
supply a key: a `decision` key in `.skim-rules.yaml` is an error, and MCP tools never call a model. skim speaks only
two typed decision wires, and no other LLM:

| Provider | Wire | Endpoint (`SKIM_SYSTEM1_ENDPOINT` overrides) | Model (`SKIM_SYSTEM1_MODEL` overrides) | Key |
| --- | --- | --- | --- | --- |
| `jev` | `POST /v1/systemone` (one noul question named `real`) | required (no public host) | required | `SKIM_SYSTEM1_API_KEY` |
| `subq` | `POST /v1/systemone` (noul and choice) | `https://api.subq.ai` | `subq-snap-1.3` | `SUBQ_API_KEY` |
| `openai` | `POST /v1/decisions` (predicate and choice) | `https://api.openai.com` | `gpt-6-luna` | `OPENAI_API_KEY` |

A provider's own key is sent only to its own host. Any other endpoint gets `SKIM_SYSTEM1_API_KEY`. Endpoints must be
https, or http on loopback, with no credentials, query or fragment. Redirects are never followed. A missing key
fails before anything is sent.

```text
skim ask <target>... --system1 p --questions '[{"name":"pure","predicate":"Is it pure?"},
                                              {"name":"layer","choice":"Which layer?","options":["ui","db"]}]'
skim check --system1 p
skim radar [--goal text] --system1 p
skim radar change [--base ref] [--head ref] --system1 p
  [--dry-run] [--max-requests n (50)] [--max-tokens n (200000)]
```

`ask` sends one request per distinct target, either a symbol or a line span of an indexed file. Each request
carries every question, and its answers are printed with provider, model, endpoint and request hash. `check
--system1` asks P(real) for each finding it shows, and `radar --system1` for each outlier not marked expected,
with its group, support, counterexamples, source lines and the member's source. Items are batched: up to 16 per
request for `subq` and `openai`, one per request for `jev`, whose only wire on record is one noul question named
`real`; choice questions and several questions are refused for `jev`. The verdict (confirmed >= 0.7, rejected <=
0.3, else uncertain) is cached per item by the hash of provider, endpoint, policy, the item's evidence and the
content hashes of the files it quotes, whatever batch it was sent in, so any of those changing asks again.
Verdicts are advice beside each finding or anomaly: findings, candidates, risk, triage, gates and exit codes are
the same with or without them, except that a failed request makes `radar` exit 1.

What is sent is filtered first:
- secret findings, env files and files that resolve outside the repository or to an env file (symbolic links) are
  never sent;
- values the secret scanner recognizes are redacted, in source, finding messages and evidence; a question that
  holds one is refused;
- a file changed since it was indexed fails that request.

`--dry-run` prints each payload and its estimated tokens and sends nothing. Requests over `--max-requests` or
`--max-tokens` fail the command before anything is sent. Each request succeeds or fails on its own: an invalid
reply, a refusal, a reply from another model or an HTTP error marks only its target, finding or anomaly (and, in a
batch, a refusal or malformed answer only its item), and nothing else is used in its place. No text of a reply or
of a transport error is shown: errors name the endpoint, the status and the size of the body. `ask` exits 1 when a request failed and 3 on a usage error.

## Embeddings (explicit, per command)

Text and call-graph ranking (BM25 over names, scopes, signatures and comments, plus PageRank) is the default and
needs nothing. A query by meaning ("where do we retry payments?") can also use embeddings, but only when the
command line names a provider for that invocation:

| Provider | Wire | Endpoint (`SKIM_EMBED_ENDPOINT` overrides) | Model (`SKIM_EMBED_MODEL` overrides) | Key |
| --- | --- | --- | --- | --- |
| `ollama` | `POST /api/embed` `{"model","input":[..]}` -> `{"embeddings":[..]}` | `http://localhost:11434` | required | none on loopback, else `SKIM_EMBED_API_KEY` |
| `openai` | `POST /v1/embeddings` (`encoding_format: float`) -> `{"data":[{"index","embedding"}]}` | `https://api.openai.com` | `text-embedding-3-small` | `OPENAI_API_KEY` on that host only, else `SKIM_EMBED_API_KEY` |

`skim embed <provider>` sends, for each symbol whose text changed since the last run, its file, kind, qualified
name, the comment above it and its source lines. Values the secret scanner recognizes are redacted, and the text
is cut to 2000 UTF-16 units. Env files, files that resolve outside the repository and files changed since indexing
are never sent. The vectors are kept as int8 (one byte per dimension) in `.skim/vectors.db`, apart from the
index. A vector belongs to one provider and model. Another model is embedded beside the vectors in use, which
keep ranking until the new model has a vector for every symbol and replaces them at once.

`skim discover <query> --embed <provider>` sends only the query, unless it holds a secret. It fuses three
rankings by reciprocal rank (k = 60): the text ranking, the cosine to each current vector, and the call-graph
prior. A vector is current while its file has the hash it was embedded from. Symbols without one rank by text and
call graph only, and the command says how many. With no current vector, a failed request or a query over
`--max-tokens`, it falls back to text and says why.

The rules are the same as System-1, kept apart from it:
- the repository, MCP and System-1 consent never enable embeddings, and System-1's variables never configure them;
- endpoints must be https (http only on loopback); redirects are never followed; replies are checked whole (count,
  index, dimensions, finite, not all zero) and never shown;
- `--dry-run` sends nothing and writes nothing (it never creates `vectors.db`);
- requests are batched 64 inputs at a time, within `--max-requests` (50) and `--max-tokens` (200000). What is
  left over is listed, and the next run sends it.

`skim embed` commits each batch, so an interrupted run keeps what it stored. It runs as a separate process when
you start it (in the background if you like), and `index`, `check`, `blast` and every command without `--embed`
never open `vectors.db`, so they are never blocked by it.

## MCP

`skim mcp --root <repo>` serves ten tools over stdio and sends their usage (targets, which tool for which
question, how to read answers) as the server's instructions at initialization:

| Tool | Answers | CLI equivalents |
| --- | --- | --- |
| `skim_explore` | start here: a brief of the repo, a directory or a file; one symbol's context; or a search with the best matches' callers, callees and effects (`query`, `scope`, `depth` brief or deep) | `explore`, `overview`, `map`, `outline` |
| `skim_discover` | where a name or text occurs: symbols, paths, code/comment/string lines | `discover`, `query symbol` |
| `skim_context` | source, flow map, callers, callees and side effects of a target; `brief`: guards, tests, peers, impact and unknowns before a change | `context` |
| `skim_show` | numbered lines of files, ranges, symbols, sections, keys | `show` |
| `skim_refs` | every reference to a symbol, grouped by file | `refs` |
| `skim_trace` | `mode` callers, callees, path (`target` to `to`), deps (a file), contract (a symbol), surface (services under `target`) or graph (`level`, `format`) | `query callers\|callees\|path`, `deps`, `contract`, `surface`, `graph` |
| `skim_slice` | forward, backward and intra slices; forward and backward cross HTTP route calls and queue topics into other services | `slice` |
| `skim_review` | uncommitted work (`mode`) with architecture drift as advice, or with `base`/`head` the blast radius of a range; both with what the change lost and the affected test files nearest first | `review`, `blast` |
| `skim_check` | rule findings by risk | `check` |
| `skim_audit` | OSV advisories for locked packages (network) | `audit` |

Every tool refreshes the index first and accepts `budget`: both the text and the structured content (data,
confidence, caveats, Next calls, citations, claims) are compacted to fit it, with the same required evidence kept. Next lines name only these ten tools.
`skim_explore` and `skim_discover` say how they read the query in `data.route`: `class` (target, file, term, name,
identifier, literal, natural or regex), `strategy` (direct, term, lexical, hybrid, regex or semantic) and, when a more
direct reading did not apply, `fallback` with why. It is decided from the query and the index alone: a target, a file
or a name of one symbol is answered directly (discover lists that symbol and searches nothing else); a name of
several symbols, an identifier or a literal by the ranked search; only a description (words with spaces) also gets
the repo map around its best matches. Meaning is used only with `--embed`.
`skim_explore` and `skim_context` also accept `reuse`: sections this server already sent unchanged, at the same
index state, become a reference to the earlier answer. After the index changed, the same request with `reuse` is
answered as a delta from the generation of the server's last whole answer to it: a `Delta since generation N`
section (and `data.delta`) lists the sections unchanged (referenced), changed and added (sent again), removed, and
the files cited then that changed or left the index (`invalidated`). An answer that was compacted by a budget, failed,
or was forgotten (the server keeps 16 answers) is no baseline: the answer is sent whole. The symbol section and the
names of an ambiguous query are always sent whole, and the structured data is never shortened. Without `reuse`,
every answer stands alone.
`skim compare`, `reproduce`, `terms`, `telemetry`, `index` and `guide` stay CLI only. `skim mcp --watch` also keeps the index current between calls.

## Install targets and watch

`skim install` registers the MCP server (`<skim> mcp --root <repo>`, with the absolute path of the running binary) in each agent's
documented config file. Each target has a project file and, with `--global`, a home-directory file:

| Target | Project file | Global file |
| --- | --- | --- |
| claude-code | `.mcp.json` | `~/.claude.json` |
| cursor | `.cursor/mcp.json` | `~/.cursor/mcp.json` |
| gemini | `.gemini/settings.json` | `~/.gemini/settings.json` |
| codex | `.codex/config.toml` | `$CODEX_HOME/config.toml` |
| copilot | `.mcp.json` | `$COPILOT_HOME/mcp-config.json` |
| devin | `.devin/mcp_config.json` | `~/.config/devin/mcp_config.json` |
| opencode | `opencode.json(c)` | `~/.config/opencode/opencode.json(c)` |

Without `--target`, install picks the agents whose config directory exists, else claude-code. It backs
up every edited file to `<file>.skim-bak`, adds a usage line to an existing AGENTS.md or CLAUDE.md, and
refuses files with comments by printing a snippet instead. `--dry-run` prints the plan.
`skim uninstall` removes exactly what install added.

`skim watch` watches the workspace with native file-system events (FSEvents/inotify via `notify`,
debounced) and runs periodic reconciling refreshes every `--interval` ms (default 10,000 ms) to catch
dropped events or changes outside watched roots. It logs to stderr.

## Telemetry (opt-in, local)

`skim telemetry on` starts recording one row per CLI command and per MCP tool call. Each row holds:

- the surface (`cli` or `mcp`);
- the command or tool name (any other name is stored as `other`);
- the outcome class (`ok`, `usage`, `target` or `error`) and the exit code;
- the duration and the token estimate of the output;
- a 16-hex pseudonym of the project, salted with a random id made at consent;
- the skim version.

It never records arguments, paths, queries, source, messages or secret values.

The records live in `$XDG_STATE_HOME/skim/telemetry.db`, or in `~/.local/state/skim` when `XDG_STATE_HOME` is unset. They are separate from `.skim/skim.db`, so deleting the index keeps them and deleting them keeps the index. The directory has mode 0700 and the files 0600.

- **Retention**: rows are deleted 30 days after they were written, on every write and inspection.
- **Inspection**: `skim telemetry` shows the state, totals per command and the latest rows.
- **Off**: `off` withdraws consent and keeps the records.
- **Clear**: `clear` deletes the records.
- **Off by default**: until `on`, no file or directory is made.
- **No project consent**: a project cannot turn it on. Consent is a file in the user's state directory, and the command is CLI only. A state directory inside the analyzed project is refused, and nothing is recorded there.
- **No network**: nothing is ever sent.
- **No effect on results**: a locked or damaged database is skipped. The command's output and exit code stay the same.

## Report

`skim report [--out path] [--base ref]` writes one self-contained HTML page with no network
requests to `<root>/.skim/report.html`, or to `--out` resolved against the current directory. The
default lies in `.skim`, which indexing skips, so writing the report never changes the next report. It contains the workspace summary, the service graph, the module graph with a focus filter
(capped at 300 nodes), findings by risk with filters, entry points with their effects, and, with
`--base`, the blast radius of the working tree. The same input gives a byte-identical page.

## CI

`skim ci` runs `blast` and `check --new-since <base>`. It writes SARIF of the new findings, appends a
markdown summary to `$GITHUB_STEP_SUMMARY` when set, and exits with the larger of the two codes.

An exported symbol that is removed, no longer exported or has another signature is WATCH (exit 1) in `blast`,
`review` and `ci` even when no user is found in the repository, since use outside it is not known. A CI job that
fails on any nonzero code therefore fails on such a change; let it fail on 2 and 3 only if you do not want that.

```yaml
name: skim
on: pull_request
permissions:
  contents: read
  security-events: write
jobs:
  skim:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with: { fetch-depth: 0 }          # blast needs the base commit
      - uses: dtolnay/rust-toolchain@stable
      - run: git clone --depth 1 https://github.com/minhtri2710/skim "$RUNNER_TEMP/skim" && (cd "$RUNNER_TEMP/skim" && cargo build --release --locked)
      - run: "$RUNNER_TEMP/skim/target/release/skim" ci --base "origin/${{ github.base_ref }}" --sarif skim.sarif
      - if: always()
        uses: github/codeql-action/upload-sarif@v3
        with: { sarif_file: skim.sarif }
```

## Known limits

- All facts are static. Dynamic dispatch, reflection, config-driven wiring and runtime-registered
  routes are not seen, and every answer says so in its caveats.
- Only TS/JS get compiler-resolved calls without a language server. Other languages resolve calls
  through scopes and declared types: a call on a value whose type the code never states (an untyped
  Python parameter, a chained call on an unknown return type) resolves only when exactly one project
  symbol has that name, else it stays unresolved. Taint follows only edges of confidence 0.75 or more,
  and a call it cannot follow passes its arguments' taint through. Taint tracks object fields up to 4
  levels deep (`a.b.c.d`); a deeper path folds into its 4-level prefix, and a write through a
  computed key taints every property of the object. C has no preprocessor: macros are not expanded, and a call reaches a
  function of another file only through a local `#include` of its header.
- The unused rules see static imports and references only. Tool configs are parsed, never run: setup files,
  bundler entries and plugin names they hold as literals, `path.resolve(__dirname, ...)`, `require.resolve`,
  `new URL(..., import.meta.url)` or const bindings count; anything computed does not. Files loaded by computed paths, framework
  conventions skim does not know (file-based routes, plugin directories) or tools that read files by
  glob show up as unused until `entries` names them. unused:export covers TS/JS, Go and Python. A Go
  export counts as used when another package of the module mentions its name; only modules with a main
  package and `internal/` packages are checked, since a library's exports are its API. A Python name
  counts as used when another Python, config or Procfile file mentions it; decorated definitions and
  names in `__all__` are never flagged.
- unused:class-member and unused:enum-member never flag constructors, overrides and implementations
  (either side), decorated or annotated members, public members of decorated classes, lifecycle and
  protocol names (Angular, React, NestJS, Web Components, Lit, Android, toString/equals/Dispose and
  the like), Python dunders, or public members of exported classes a package.json main, module,
  types, exports or browser entry exposes. A class or enum read by a computed name (`this[key]`,
  `getattr(self, name)`, `Object.values(E)`) is skipped as a whole, and check names it in a caveat.
  Python, Java, C# and Kotlin get only non-public members, and only when the name occurs nowhere
  else in files of the language (Java and Kotlin together): the scope resolver leaves no fact for a
  use it cannot bind. Members used only through reflection, templates or serialization are flagged;
  triage them or decorate them.
- Pattern rules match syntax, not data flow: a pattern for `exec($CMD)` does not know where `$CMD`
  came from. Use taint for that.
- Taint knows only the catalog's sources, sinks and sanitizers. Custom validation helpers need a
  `sanitizers` entry. Guards are recognized for allowlist checks (includes/has/test) and prefix checks
  (startsWith).
- Secret and Terraform checks are heuristics. Terraform variables, modules and computed values are not
  resolved.
- Service linking needs literal or statically resolvable URLs and topics. Calls built at runtime stay
  unlinked, and topic publishers outside the built-in catalog are not recognized.
- The index schema is version 1 and changes in place before the first release. After an upgrade that changes it,
  the next command or `skim mcp` rebuilds `.skim/skim.db` from the sources and says so on stderr; only cached
  `--system1` verdicts are lost. A file there that is not only a skim index is refused and left as it is.
- `.skim` is written without the secret values that `check` recognizes in the files it scans, indexed or not (JSON, YAML,
  properties), and without those that an env file (`.env`, `.env.*`; not `.env.example` and the like) declares, also when git
  ignores it. It does hold hashes from which a weak value can be guessed, so do not share the directory. Of an ignored
  env file only its path, file data such as size and times, and whether it holds such a value are kept, and no command
  shows its content.
  - Redacted in every file is a value of at least 16 characters that `check` recognizes or that looks random. So a long
    version tag, a role ARN or a dated model name in an env file can be redacted in source too: let it through with
    `secrets.allow` in `.skim-rules.yaml`. A shorter or plainer value, such as a word in `.env`, is redacted only where it
    is declared.
  - Not known, and so not redacted elsewhere, is a value declared only in: a file that `exclude` names; an ignored file of
    another name (`.envrc`, `local.yaml`) or in a directory git ignores as a whole; an env file outside the project, such
    as at the root of a monorepo when only a package is opened, or in the main checkout when skim runs in another git
    worktree; an earlier version of an ignored env file; a dependency that is not indexed.
  - Inside a value of an env file these are known by themselves, as written and percent-decoded, if they are 16 characters
    or more and look random: the password of a URL, or its user name if it has no password, the values of its query, and
    JSON strings under a key such as `password` or `token`. So a query value that is an id, a dated model name or a long
    name with digits or a region (`production-eu-west-1`) is redacted in source too. `secrets.allow` lets such a part
    through; where it matches the whole value, the parts are shown as well.
    Not known: a shorter or plainer one; a URL password with an unencoded `/`, `?`, `#`, comma, semicolon, bracket of
    any kind, `|`, quote, backtick, backslash or space, and the decoded form of one with a comma, semicolon, bracket, `|`,
    backslash or space; a secret in the path of a URL; JSON under another key; an item of a comma-separated list;
    `password=` in a connection string that is no URL; the value on the first line of a file that starts with a byte
    order mark. A value over several lines is read line by line, so a URL or a JSON key and its string that are split
    between two lines are not known either.
  - A file that cannot be read, an env file over 1 MB and an env file that links out of the project are named in a caveat.
    A file edited or a revision indexed meanwhile is stored with the values that only such a file declares, until it can
    be read and skim has indexed again. Meanwhile `review` can fail, `blast` too if git tracks the unreadable file, and
    `show`, `context` and `explore` can print a value that only this file declares, with the caveat.
  - When a value becomes a secret, the old text stays in `.skim` while another process reads the index or builds a
    revision index, until that has ended and skim has indexed once more. A review that already runs may still show it.
  - `index.scip` and `report.html` keep a value that becomes a secret after the export until they are exported again.
  - A value that is also the name of a symbol is not redacted elsewhere; once that symbol is gone, the value stays in
    what is stored of other files until they change.
  - A finding file of `reproduce` made before the index held its text this way answers "with other evidence" where the
    finding quotes a secret, though the code is the same: write it again.
- A damaged `.skim/skim.db` is rebuilt the same way by the command or `skim mcp` that meets the damage, as long as its
  list of tables can still be read whole and names only skim's. Otherwise it is left as it is, and the error says what
  to move away. The rebuild needs free disk space of about three times the index. Damage is what SQLite can detect: it
  keeps no checksums, so a changed letter goes unnoticed or makes commands fail until `.skim/skim.db` is moved away.
  A damaged `vectors.db` is never replaced, since its vectors may have cost money.
- Another program that shortens `.skim/skim.db` at the moment a command reads it ends that command with SIGBUS, as the
  file is mapped into memory. The next command treats the file as damaged.
- Two commands that index one project at once: the second waits up to 30 s for the first (120 s for one that rebuilds
  a damaged index), says so on stderr, and then ends with an error. Commands that find nothing to index do not wait.
- Large TypeScript monorepos need memory: in the recorded Rust measurements, a cold check of ts-outline
  peaks around 1.12 GB RSS (persistent MCP server ~1.33 GB; the older Bun build peaked at 2.26 GB), and a
  cold check of the 2,740-case Java OWASP Benchmark takes ~19 s (~870 MB RSS). Rust macros are not
  expanded, Java `@Qualifier` is not honoured, and `compile_commands.json` only evaluates `-D`/`-U`
  flags without running the compiler. docs/benchmark.md has the measured numbers and caveats per repository.
