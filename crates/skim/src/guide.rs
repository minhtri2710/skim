//! The agent usage guide and the MCP instructions (src/guide.ts).

pub const GUIDE: &str = r#####"skim answers questions about a codebase from a local fact graph (symbols, calls, imports,
side effects, entry points). Depth per language:
  TS/JS: types (TypeScript compiler): exact call resolution, statement slices and flow maps.
  Python, Go, Java, Rust, Ruby, PHP, C#, C/C++, Bash, Kotlin, Swift, Scala, Dart, Elixir, Lua: syntax
  (tree-sitter): symbols and imports; calls
  resolved through lexical scopes and declared or inferred types (provenance scope: 0.85 typed, 0.75
  inherited, 0.7 interface dispatch, 0.6 bare name with one candidate; several candidates without type
  evidence stay unresolved:<name>). All but Bash, Elixir and Lua also get references, statement slices, flow maps and taint
  (variables by lexical scope). Opt-in exact targets from local
  language servers: lsp: {enabled: true, servers: {python|go|java|rust|csharp: {command: [...]}},
  timeoutMs, concurrency} in .skim-rules.yaml (defaults pyright-langserver --stdio, gopls, jdtls,
  rust-analyzer, csharp-ls; provenance lsp 0.95; answers cached in .skim/lsp-cache.json).
  Side effects and entry points: Python (requests/httpx, DB-API SQL, SQLAlchemy, Django ORM, boto3,
  kafka, celery; Flask/FastAPI routes, Django urls, celery tasks), Go (net/http, database/sql, sarama/
  kafka-go; http.HandleFunc, gin/echo/chi), Java (Spring JdbcTemplate/RestTemplate/WebClient/
  KafkaTemplate; @*Mapping, @KafkaListener, @RabbitListener), TS/JS incl. NestJS controllers and
  @MessagePattern/@EventPattern. Add your own in .skim-rules.yaml:
    effects: [{language, module, member, kind, operation, idempotent}]
    entryPoints: [{language, pattern: decorator|call, name, kind, retryable}]
  SQL: .sql files and SQL text passed to database calls are parsed (never run): tables and views
  with their keys, the tables each statement reads and writes (joins, subqueries, CTEs); a table
  from a run-time value is "?", text built at run time that no dialect parses is a "dynamic" effect,
  static text none parses "unparsed". callers of a table (db/schema.sql:payments) are the code
  reading or writing it (uses-table edges).
  Other recognized languages: recorded with language and hash only.

Targets (one syntax everywhere, paste them back verbatim):
  <relpath>:<qualifiedName>   src/db.ts:saveOrder, src/a.ts:Class.method, src/routes/orders.ts:callback@9
  <relpath>:<line>            src/db.ts:8   (the innermost symbol containing the line)
  <relpath>:<start>-<end>     src/db.ts:7-9
  shorter, when exactly one symbol matches: a file, a name (saveOrder), a qualified name (Class.method)
  or <relpath>:<name>; several matches (overloads @<line>, one name in two files) list their targets

Workspaces: without <root>/skim.workspace.yaml the root is one project and paths are root-relative.
With it ({projects: [{name, path}]}), every path is <project name>/<path in the project>, e.g. orders/src/db.ts.
Files: git-tracked and untracked-but-not-ignored files (a directory walk outside git), minus the
exclude regexes of .skim-rules.yaml.

Which tool for which question (CLI command / MCP tool):
  Where do I start?                   skim explore [query] [--scope p] [--depth brief|deep] / skim_explore
      no query: brief of the repo, a directory or a file; a target or a name unique under the scope:
      its context; a name of several symbols: their targets, none chosen; other text: matches with
      the best ones' callers, callees and effects; fits the budget
  What is this codebase?              skim overview [--scope dir]   / skim_explore
  What should I read first?           skim map [--focus=<t>,...] [--budget=n]   / skim_explore
      files ranked by PageRank over references, toward the focus or the working-tree changes,
      with their most used symbols' signatures, cut to the token budget (default 1024)
  Where is X defined?                 skim query symbol X           / skim_discover
  Where does X occur at all?          skim discover X [--in code|comments|strings|all] [--regex] [--scope dir]
                                                                    / skim_discover
      symbols first, then file paths, then text lines tagged code/comment/string
  Read code or docs                   skim show <t>[,<t>...]        / skim_show
      files, line ranges (f:3-9,20-25), symbols (f:name), markdown sections (f.md:Heading),
      yaml/json keys (f.yaml:a.b)
  What does a file import / who imports it?
                                      skim deps <file>              / skim_trace mode=deps
  How do two functions differ?        skim compare <a> <b>          (CLI only)
  What is this symbol's contract?     skim contract <t>             / skim_trace mode=contract
      signature, entry points it is or that reach it, own and transitive effects, callers, calls,
      external modules, tests that reach it, impact (transitive callers, other services), unknown
  What does each service expose and call?
                                      skim surface [--scope dir]    / skim_trace mode=surface
      routes served (handler, declared in an API spec), routes called, topics, tables, other entry
      points, and what the index points to but could not resolve
  Draw the dependency graph?          skim graph [--level=module] [--focus=<t>] / skim_trace mode=graph
      symbol (calls), module (imports) or project level; dot, mermaid or json (MCP: mermaid, json)
  What is in this file?               skim outline <file>            / skim_explore scope=<file>
      symbols of code, headings of markdown, keys of yaml/json, first lines of other text
  What does this code do and touch?   skim context <target>          / skim_context
      source, flow map (decisions, loops, actions, exits with reads/writes/calls),
      direct callers and callees, own and transitive side effects
  Where is this used at all?          skim refs <t> [--kind=type]    / skim_refs
      calls (also through implemented interface members), reads, writes, type names and
      import/export clauses, grouped by file; with lsp.enabled the language server's references
  Who calls this (transitively)?      skim query callers <t> --depth=3 / skim_trace mode=callers
  What does this call?                skim query callees <t>         / skim_trace mode=callees
  How does A reach B?                 skim query path <a> <b>        / skim_trace mode=path
  Which I/O does a handler cause?     skim slice <t> --forward --effects / skim_slice mode=forward effects=true
      only functions on a path to a side effect (db, queue, http, fs, process) are kept
  Which entry points reach this?      skim slice <t> --backward      / skim_slice mode=backward
  What feeds the call on this line?   skim slice <file>:<line> --intra / skim_slice mode=intra
  What does my change break?          skim blast [--base=<ref>]      / skim_review base=<ref>
      SAFE (exit 0), WATCH (1: reaches entry points or side effects, or an exported contract removed
      or changed without a known user), BREAKING (2: the same with users in other files, removed
      route or topic); "Lost" lists exported symbols, re-exports, entry points and effects that are
      gone, apart from what moved and what is not known
  Vulnerable dependencies?            skim audit [--refresh]         / skim_audit (uses the network)
      OSV advisories for locked packages, with fixed versions and reachability; cached in
      .skim/osv, after which skim check lists them as vuln:<id> offline
  Which services call each other?     skim index, then skim check: services are workspace projects and
      dirs with package.json/go.mod/pyproject.toml/catalog-info.yaml (a Backstage Component names
      the service and its owner; an API entity's definition declares routes); outbound HTTP links
      to routes (code, openapi*.yaml, API entities) by method and path, publishers to consumers by
      topic; skim.workspace.yaml
      services: {payments: [payments.internal]} maps hosts; rules shared-database,
      unowned-service, deprecated-api, unmatched-route-call, orphan-topic, openapi-drift (declared vs
      served routes), service-boundary (opt-in: imports of another service's files); blast reports a removed
      or changed route, contract or topic as BREAKING with the consumer call sites
  Review my uncommitted work?         skim review [--staged|--all]   / skim_review
      changed symbols with signatures before and after, untracked-file outlines, blast radius,
      rule findings the change introduces or resolves, and architecture drift as advice (new
      cross-service imports, files whose importers grew, concentration points, usual co-change
      partners left out, from at most 300 commits before the base); drift never sets the exit code
  Rule violations?                    skim check                     / skim_check
  Only findings my change added?      skim check --new-since=<ref>   / skim_check newSince=<ref>
  What should I fix first, and who?   skim check [--owner @team] [--min-risk 50]
      open findings by risk 0-100 (severity x reachable from an entry point x confidence), with
      the owner from CODEOWNERS or git blame
  Not a real problem?                 skim triage <id-prefix> false-positive|accepted-risk|wont-fix|fixed
      --note "why"; writes .skim-triage.yaml (commit it); check hides it and it no longer fails
      the exit code; check --all shows it
  Is this finding still there later?  skim reproduce <id-prefix> [--out=<path>]  (CLI only)
      fingerprint (rule, location, evidence hash, revision, config and source hashes; no source or
      secret); skim reproduce --verify <path>: reproduced (exit 0), different, gone or
      inconclusive (exit 1), with what drifted
  Where is the code that does X, by meaning?  skim discover "<words>" --embed ollama|openai
      (CLI only; sends the query) after skim embed ollama|openai, which sends redacted symbol text once
  What do I use skim for, and how long does it take?  skim telemetry on  (CLI only, off by default)
      local records of command names, outcomes, durations and token estimates for 30 days; never
      arguments, paths or source, never sent; skim telemetry shows them, clear deletes them
  Gate a pull request?                skim ci [--base=<ref>] [--sarif=<path>]  (CLI only)
      blast + check --new-since base; SARIF file, $GITHUB_STEP_SUMMARY markdown, max exit code
  PR comment or summary text?         --format=markdown on blast, review, check
      forbidden imports, layers and cycles from .skim-rules.yaml, and idempotency: retryable
      webhooks and queue consumers that write without an upsert, a dedupe check or claim keyed by the
      delivery and deciding the write (a claim committed with it), or an idempotency key from the delivery;
      package rules (undeclared, dev-in-prod, deprecated, types:missing) are on by default;
      allowed and reachable (transitive) rules apply when configured;
      unused:file (no entry file reaches it), unused:export (TS/JS: no other file uses it, types and
      re-exports count; Go: no other package; Python: no other file) and unused:dependency (nothing
      imports, runs or configures it); entry files are package.json main/exports/bin/scripts, entry
      points, tests, framework conventions (Next.js app/ and pages/, Astro, SvelteKit, Remix and
      Cypress when the package depends on them, tool configs, angular.json, turbo.json, stories,
      migrations), commands of GitHub Actions run: steps, and entries: in .skim-rules.yaml;
      workspace packages (package.json workspaces, pnpm-workspace.yaml) count as installed, and an
      import of one makes the importing package's dependency on it used;
      taint:<rule>: request input reaching SQL, shell, eval, file paths, redirects, outbound URLs,
      HTML or deserializers, across calls and per object field (TS/JS through the compiler,
      confidence 0.9; Python, Go, Java, Rust, C#, Kotlin, Ruby, PHP, Swift, Scala, Dart, C/C++ along scope or lsp call edges of
      confidence >= 0.75, confidence the weakest edge used);
      add rules under taint: in .skim-rules.yaml, turn off with taintEnabled: false;
      pattern:builtin/<rule>: hard-coded JWT keys, disabled TLS verification, md5/sha1 password
      hashes, Math.random/random tokens, SQL built from strings, shell=True, unsafe deserialization,
      dynamic eval, wildcard CORS with credentials, unsafe innerHTML, insecure cookies, weak ciphers,
      JWT none algorithm, debug servers (builtinPatterns: false turns the pack off); pattern:<id>: your structural patterns under patterns: in
      .skim-rules.yaml (code snippets with $X, $$$X, any/all/not, inside/notInside, where regex/type);
      secrets:<kind> (provider keys, private keys, JWTs, high-entropy password literals, committed
      .env; values redacted; secrets.allow for test values) and iac:<check> for Dockerfile,
      docker-compose, Kubernetes and Terraform (heuristic)
  Are the findings real?              skim check --system1 jev|subq|openai asks a decision model
      for P(real) of each shown finding (CLI only, per invocation; advice beside the static result)
  A yes/no or choice question about code  skim ask <target>... --system1 p --questions <json>

Reading the output:
  confidence: high/medium/low from the provenance of the facts used (ast: TS syntax, type: compiler
  resolution, syntax: tree-sitter facts, scope: tree-sitter calls resolved through scopes and declared
  types, lsp: language-server answers, declaration: OpenAPI/config, scan: scanners,
  rule: rule evaluation, decision: decision model verdict, git: diff). Interface calls resolved by
  dispatch to implementations are medium.
  caveat: limits of the evidence. All facts are static; dynamic dispatch, reflection and config-driven
  calls are not seen.
  Next: exact follow-up commands for the same question.
  N| line: a source line, verified against the index it was read with (JSON: citations with the hash).
  status: supported, partial, inconclusive or contradicted, with the gaps (unresolved call, depth cut,
  value read, tied route): only gaps in the facts set it, never confidence. Shown when not supported.
  Output over the token budget is compacted: guards, "none" answers, claim statuses and path steps are
  kept, other lines go with "... N lines omitted (a-b): <command that shows them>"; when the budget
  cannot hold that evidence the answer says "insufficient". Ask again narrower or with a larger budget.

Setup (CLI only):
  Register skim with your agent       skim install [--target claude-code,cursor,gemini,codex,copilot,devin,opencode]
                                      [--global] [--dry-run]; skim uninstall removes exactly that
  Share a browsable overview          skim report [--out <path>] [--base <ref>]: one offline HTML page
                                      (default .skim/report.html) with services, module graph, findings,
                                      entry points and blast
  Hand the index to other tools       skim export --format scip [--out <path>]: scip.Index protobuf
                                      (default .skim/index.scip) with definitions, references (UTF-16
                                      ranges), signatures and implementation relationships
  Keep the index warm while editing   skim watch [--interval ms] or skim mcp --watch (filesystem events plus periodic reconciliation)

The index updates itself incrementally before every read, so answers always match the files on disk.
"#####;

pub const MCP_INSTRUCTIONS: &str = r#####"skim answers code questions from a local fact graph (symbols, calls, imports, side effects, entry
points; TS/JS through the TypeScript compiler, 16 more languages through tree-sitter scopes). The index refreshes
itself before every call.

Start with skim_explore: no query for a brief of the repository; scope=<dir or file> for a directory or a file;
query=<target or name> for one symbol's context; query=<text> to search. depth=deep gives more; budget bounds it.

Targets (paste them back verbatim): <relpath>:<qualifiedName> (src/db.ts:saveOrder, src/a.ts:Class.method,
src/routes/orders.ts:callback@9), <relpath>:<line> or <relpath>:<start>-<end>; a file, name or qualified name works
when exactly one symbol matches, else the error lists the targets.

Tools:
  skim_explore   start here: repo, directory, file, symbol or search brief
  skim_discover  where a name or text occurs: symbols, then paths, then code/comment/string lines
  skim_context   source, flow map, callers, callees and side effects of a target; brief=true: what to know before
                 changing it (guards, tests, peers, impact, unknowns)
  skim_show      numbered lines of files, ranges, symbols, markdown sections or yaml/json keys
  skim_refs      every reference to a symbol (calls, reads, writes, types, imports), grouped by file
  skim_trace     mode=callers|callees (transitive, across services), path (target -> to), deps (a file's imports and
                 dependents), contract (a symbol's signature, effects, entry points, reaching tests and impact),
                 surface (per service the routes, topics and tables), graph (symbol, module or project level,
                 mermaid or json)
  skim_slice     forward: call paths to side effects; backward: callers up to entry points (both across HTTP
                 route calls and queue topics into other services, with path confidence); intra: the
                 statement slice of the calls on a line
  skim_review    uncommitted work (mode worktree|staged|branch), or with base/head the blast radius of a range:
                 SAFE, WATCH (reaches entry points or effects, or a contract lost without a known user),
                 BREAKING (contract with users in other files), what the change lost or moved, and the
                 affected test files nearest first
  skim_check     rule findings (architecture, idempotency, taint, unused code, secrets, IaC, cached
                 vulnerabilities) sorted by risk, with evidence and owners
  skim_audit     USES THE NETWORK: OSV advisories for locked packages

skim_explore and skim_context take reuse=true to replace sections this server already sent unchanged (never the
symbol itself or the names to choose from) with a reference to the earlier answer. After an edit, the same request
with reuse=true answers as a delta from the last whole answer: a "Delta since generation N" section lists the
sections unchanged (referenced), changed and added (sent), removed, and the files whose earlier citations no longer
hold (invalidated); with no whole earlier answer it is a full answer. Callers and callees that
overlap uncommitted changes are marked (changed) and listed first among equals.

Every answer has confidence (from the provenance of the facts: ast, type, syntax, scope, lsp, ...), caveats
(limits of the static evidence) and Next: lines, exact calls to continue with. Output over the budget is
compacted; ask again with a narrower target or a larger budget.
"#####;
