# skim

Local code intelligence for coding agents and CI. skim indexes a repository into an SQLite fact graph
(`.skim/skim.db`: symbols, calls, imports, side effects, entry points, services) and answers questions
from it as a CLI and as an MCP server. Every fact carries its provenance (how it was derived and with
what confidence). The index updates incrementally before every read. Nothing leaves the machine except
`skim audit` and the opt-in decision model.

## What it combines

One tool and one index cover work that is usually spread over several tools:

- Code navigation (symbol search, outline, show, callers/callees, call paths, references, context), like an LSP-backed agent toolkit.
- A ranked repo map (`map`): files ordered by PageRank over references toward your focus or your uncommitted changes, with their key signatures, within a token budget.
- Program slices and side-effect maps: which I/O a handler causes, and which entry points reach a function.
- Blast radius of a change (`blast`, `review`): SAFE, WATCH or BREAKING against a git base.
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
| cubic | opt-in decision model with cached confirmed/rejected/uncertain verdicts (`check --hide-rejected`), `triage`, `review`, `ci` | | production-log analysis and auto-fix pull requests (a hosted service) |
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

Checks: `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`. The benchmark harness in `bench/` is separate TypeScript tooling run with Bun and is not needed to build or use skim.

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
Django ORM, boto3, kafka, celery; Flask, FastAPI, Django urls, celery tasks), Go (net/http, database/sql,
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
-go, -java, -rust, -ruby, -php, -bash, -lua 0.4.1 and -scala 0.24.0 (all MIT). C and C++ (tree-sitter-cpp at
12bd6f7), C# (tree-sitter-c-sharp at 485f0ba), Dart (UserNobody14/tree-sitter-dart at d4d8f3e), Kotlin
(tree-sitter-kotlin 0.3.8, MIT, fwcd), Swift (tree-sitter-swift 0.4.3, MIT, alex-pinkus) and Elixir
(tree-sitter-elixir 0.1.1, Apache-2.0) are vendored in `crates/skim-grammars/vendor/<name>/` with their
licenses and built by `crates/skim-grammars/build.rs`.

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
skim query symbol <text> [--limit n]               find symbols
skim query callers|callees <target> [--depth n]    transitive callers or callees
skim query path <from> <to>                        shortest call path
skim outline <file>                                symbols, markdown headings or yaml/json keys of a file
skim show <target>[,<target>...]                   numbered lines of files, ranges, symbols, sections, keys
skim discover <query> [--in code|comments|strings|all] [--regex] [--scope dir]
                                                   symbols, then paths, then text lines
skim deps <file>                                   imports, external modules and dependents
skim overview [--scope dir]                        languages, directories, entry points, hubs, effects
skim compare <a> <b>                               two targets side by side
skim context <target>                              source, flow map, callers, callees and effects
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
           [--owner o] [--min-risk n] [--hide-rejected]
                                                   exit 0 no open error finding, 1 open errors, 3 failure
skim triage <id-prefix> <status> [--note text] [--by name]
skim audit [--refresh]                             OSV advisories for locked packages (network)
skim ci [--base ref] [--sarif path]                blast + check --new-since base, for pull requests
skim report [--out path] [--base ref]              one offline HTML page (default .skim/report.html)
skim export --format scip [--out path]              the index as a SCIP file (default .skim/index.scip)
skim watch [--interval ms]                         keep the index current by polling
skim mcp [--watch] [--interval ms]                 stdio MCP server
skim install|uninstall [--target t,...] [--global] [--dry-run]
skim guide                                         which command answers which question
```

Targets are `<relpath>:<qualifiedName>` (`src/db.ts:saveOrder`, `src/a.ts:Class.method`,
`src/routes/orders.ts:callback@9`), `<relpath>:<line>` or `<relpath>:<start>-<end>`. Global options:
`--root <dir>`, `--json` (`{ title, confidence, caveats, next, data }`) and `--budget <tokens>` to
compact text and JSON output. `skim guide` prints the full question-to-command map that agents use.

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

decision: { enabled: false }            # see "Decision model"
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

## Audit (network)

`skim audit` reads package-lock, bun.lock, yarn.lock, pnpm-lock, requirements.txt, poetry.lock, go.sum,
Cargo.lock and Gemfile.lock. It asks OSV (`SKIM_OSV_URL` overrides the endpoint) which pinned versions
have advisories, and reports fixed versions and whether entry points reach a module that imports the
package. Results are cached in `.skim/osv`. After that, `skim check` reports them as `vuln:<id>` offline.
This is the only command that uses the network by default.

## Decision model (opt-in)

By default skim is static and offline. To have `check` judge each finding, enable a System One decision
model. skim speaks the Jev wire API (`POST <endpoint>/v1/systemone`). It asks one question per finding,
P(the finding is real), with the rule's evidence as the state.

```yaml
decision:
  enabled: true
  endpoint: http://127.0.0.1:8017       # server root; skim appends /v1/systemone
  model: jev-latest
  confirmAbove: 0.7                     # P(real) >= 0.7 -> confirmed
  rejectBelow: 0.3                      # P(real) <= 0.3 -> rejected; in between -> uncertain
  concurrency: 4
  timeoutMs: 30000
```

A bearer key, if needed, comes only from `SKIM_DECISION_API_KEY`. Verdicts are cached until the
evidence, question or model changes. `--hide-rejected` hides rejected findings. Any failed request
makes `check` exit 3 with the endpoint in the message, and no verdict is invented.

## MCP

`skim mcp --root <repo>` serves ten tools over stdio and sends their usage (targets, which tool for which
question, how to read answers) as the server's instructions at initialization:

| Tool | Answers | CLI equivalents |
| --- | --- | --- |
| `skim_explore` | start here: a brief of the repo, a directory or a file; one symbol's context; or a search with the best matches' callers, callees and effects (`query`, `scope`, `depth` brief or deep) | `explore`, `overview`, `map`, `outline` |
| `skim_discover` | where a name or text occurs: symbols, paths, code/comment/string lines | `discover`, `query symbol` |
| `skim_context` | source, flow map, callers, callees and side effects of a target | `context` |
| `skim_show` | numbered lines of files, ranges, symbols, sections, keys | `show` |
| `skim_refs` | every reference to a symbol, grouped by file | `refs` |
| `skim_trace` | `mode` callers, callees, path (`target` to `to`), deps (a file) or graph (`level`, `format`) | `query callers\|callees\|path`, `deps`, `graph` |
| `skim_slice` | forward, backward and intra slices; forward and backward cross HTTP route calls and queue topics into other services | `slice` |
| `skim_review` | uncommitted work (`mode`) with architecture drift as advice, or with `base`/`head` the blast radius of a range, with the affected test files nearest first | `review`, `blast` |
| `skim_check` | rule findings by risk | `check` |
| `skim_audit` | OSV advisories for locked packages (network) | `audit` |

Every tool refreshes the index first and accepts `budget`: both the text and the structured content (data,
confidence, caveats, Next calls) are compacted to fit it. Next lines name only these ten tools.
`skim_explore` and `skim_context` also accept `reuse`: sections this server already sent unchanged, at the same
index state, become a reference to the earlier answer. The symbol section and the names of an ambiguous query are
always sent whole, and the structured data is never shortened. Without `reuse`, every answer stands alone.
`skim compare`, `index` and `guide` stay CLI only. `skim mcp --watch` also keeps the index current between calls.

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

`skim watch` polls file sizes and mtimes (no file-system events) and reindexes changed files
incrementally. It logs to stderr.

## Report

`skim report [--out path] [--base ref]` writes one self-contained HTML page with no network
requests to `<root>/.skim/report.html`, or to `--out` resolved against the current directory. The
default lies in `.skim`, which indexing skips, so writing the report never changes the next report. It contains the workspace summary, the service graph, the module graph with a focus filter
(capped at 300 nodes), findings by risk with filters, entry points with their effects, and, with
`--base`, the blast radius of the working tree. The same input gives a byte-identical page.

## CI

`skim ci` runs `blast` and `check --new-since <base>`. It writes SARIF of the new findings, appends a
markdown summary to `$GITHUB_STEP_SUMMARY` when set, and exits with the larger of the two codes.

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
  came from. Use taint for that. The Dart grammar has no call or member node; skim folds each
  `.b` and `(c)` selector with the code before it, so `$X.b($$$)` binds and matches `a.b(c)`.
- Taint knows only the catalog's sources, sinks and sanitizers. Custom validation helpers need a
  `sanitizers` entry. Guards are recognized for allowlist checks (includes/has/test) and prefix checks
  (startsWith).
- Secret and Terraform checks are heuristics. Terraform variables, modules and computed values are not
  resolved.
- Service linking needs literal or statically resolvable URLs and topics. Calls built at runtime stay
  unlinked, and topic publishers outside the built-in catalog are not recognized.
- The index schema is version 1 and changes in place before the first release. After an upgrade, delete
  `.skim` and run `skim index`.
- Large TypeScript monorepos need memory: a cold check of ts-outline peaks above 2 GB, and the OWASP
  Benchmark cold check takes tens of seconds. docs/benchmark.md has the measured numbers per repository.
