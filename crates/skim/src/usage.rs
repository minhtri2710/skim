//! The help text (kept in step with the commands in cli.rs).

pub const USAGE: &str = r#"Usage: skim <command> [options]

Commands:
  index [path]                                   Index the project into .skim/skim.db
  explore [query] [--scope path] [--depth brief|deep] [--budget n]
                                                 Start here: no query: a brief of the repo, a directory (overview and
                                                 repo map) or a file (outline, deps, exported symbols by callers);
                                                 a target or unique symbol name: its context (deep adds refs and
                                                 deps); other text: matches with the best ones' callers, callees and
                                                 effects; fits the budget (default 2048 brief, 6144 deep)
  query callers|callees <target> [--depth n]     Transitive callers or callees
  query symbol <text> [--limit n]                Find symbols by name or path
  query path <from-target> <to-target>           Shortest call path
  slice <target> [--forward|--backward|--intra] [--effects] [--depth n]
                                                 forward: call paths to side effects (--effects adds statement slices)
                                                 backward: callers up to entry points
                                                 intra: statement slice of the calls on a <relpath>:<line> target
  context <target>                               Source, callers, callees, effects and flow map of a target
  refs <target> [--kind call|read|write|type|import|all]
                                                 Every reference to a symbol, grouped by file: calls (also through the
                                                 interface members it implements), reads, writes, type names, imports
  outline <file>                                 Symbols of code; headings of markdown; keys of yaml/json (depth 2);
                                                 the first lines of other text
  show <target>[,<target>...]                    Numbered lines of files, ranges (f:3-9,20-25), symbols (f:name),
                                                 markdown sections (f.md:Heading) and yaml/json keys (f.yaml:a.b)
  discover <query> [--in code|comments|strings|all] [--regex] [--scope path]
                                                 Symbols by name, then file paths, then text in workspace files
  deps <file>                                    Imports, external modules and dependents of a file (any language)
  overview [--scope path]                        Languages, directories, entry points, most-imported modules and
                                                 side effects per project
  map [--focus target,...] [--budget n]          Files ranked by PageRank over references (toward the focus, else the
                                                 working-tree changes) with their top symbols' signatures, filled
                                                 in rank order up to the budget (default 1024 tokens)
  compare <target-a> <target-b>                  Signature, size, callers, callees and effects side by side
  graph [--level symbol|module|project] [--format dot|mermaid|json] [--focus target] [--depth n]
                                                 Dependency graph (default: module level as a mermaid packet);
                                                 dot and mermaid print the bare diagram; --focus keeps nodes within
                                                 --depth hops (default 2) of a symbol, file or project
  blast [--base <ref>] [--head <ref>] [--format text|json|markdown]
                                                 Blast radius of a change (exit 0 SAFE, 1 WATCH, 2 BREAKING, 3 failure)
                                                 base: merge-base with origin/main, else main, else HEAD~1
                                                 head: the working tree unless given
  review [--staged|--all] [--format text|json|markdown]
                                                 Changed symbols, untracked-file outlines, blast radius and findings
                                                 introduced or resolved; default: working tree (staged, unstaged and
                                                 untracked) against HEAD; --staged: the git index against HEAD;
                                                 --all: the working tree against the blast base (exit as blast, at
                                                 least 1 with an introduced error finding; 3 failure)
  check [--format text|json|markdown|sarif] [--rule id] [--hide-rejected] [--new-since <ref>] [--all]
        [--owner <owner>] [--min-risk n]         Run every rule; open findings sorted by risk (0-100), each with its
                                                 owner (CODEOWNERS, else git blame); --all adds triaged findings; exit
                                                 0 no open error finding, 1 open error findings, 3 failure;
                                                 --new-since reports only findings absent at <ref>; with
                                                 decision.enabled in .skim-rules.yaml a decision model judges each
                                                 finding (key: env SKIM_DECISION_API_KEY)
  triage <id-prefix> <status> [--note text] [--by name]
                                                 Record a decision on a finding in .skim-triage.yaml (commit it);
                                                 status: false-positive, accepted-risk, wont-fix, fixed, or open to
                                                 remove the entry
  audit [--refresh]                              Known vulnerabilities of locked packages (package-lock, bun.lock, yarn,
                                                 pnpm, requirements.txt, poetry, go.sum, Cargo, Gemfile) from OSV, with
                                                 reachability; uses the network (SKIM_OSV_URL overrides the endpoint);
                                                 results are cached in .skim/osv and check reports them offline
                                                 (exit 0 none, 1 high or critical, 3 failure)
  ci [--base <ref>] [--sarif <path>] [--format text|markdown]
                                                 blast + check --new-since <base>: writes SARIF of the new findings,
                                                 appends a markdown summary to $GITHUB_STEP_SUMMARY when set, exits
                                                 with the larger of the blast and check codes (3 failure)
  report [--out <path>] [--base <ref>]           One self-contained HTML page (no network): workspace summary, service
                                                 graph, module graph with a focus filter, findings by risk with filters,
                                                 entry points with their effects, and the blast radius against --base;
                                                 written to --out (relative to cwd) or <root>/.skim/report.html
  export --format scip [--out <path>]            The index as a SCIP file (scip.Index protobuf: documents, definition and
                                                 reference occurrences with UTF-16 ranges, symbol signatures and
                                                 implementation relationships) for other code-intelligence tools; written
                                                 to --out (relative to cwd) or <root>/.skim/index.scip
  watch [--interval ms]                          Keep the index current: polls file sizes and mtimes every interval
                                                 (default 500, min 100) and reindexes incrementally; logs to stderr
  mcp [--watch] [--interval ms]                  Run the stdio MCP server; --watch also keeps the index current
  install [--target t[,t...]] [--global] [--dry-run]
                                                 Register the skim MCP server with coding agents (claude-code, cursor, gemini, codex, copilot, devin, opencode);
                                                 default: the agents whose project or global config directory exists,
                                                 else claude-code; project files unless --global; adds a usage line
                                                 to an existing AGENTS.md/CLAUDE.md; backs up edited files to
                                                 <file>.skim-bak; files with comments are refused with a snippet
  uninstall [--target t[,t...]] [--global] [--dry-run]
                                                 Remove exactly what install added
  guide                                          Print the agent usage guide

Targets: <relpath>:<qualifiedName>, <relpath>:<line> or <relpath>:<start>-<end>

Global options:
  --root <dir>   Project root (default: cwd)
  --json         JSON output: { title, confidence, caveats, next, data }
  --budget <n>   Compact text and --json output to about n tokens (chars/4)
"#;
