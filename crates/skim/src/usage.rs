//! The help text (kept in step with the commands in cli.rs).

pub const USAGE: &str = r#"Usage: skim <command> [options]
       skim help [command]
       skim --version

Commands:
  index [path]                                   Index the project into .skim/skim.db
  explore [query] [--scope path] [--depth brief|deep] [--budget n]
                                                 Start here: no query: a brief of the repo, a directory (overview and
                                                 repo map) or a file (outline, deps, exported symbols by callers);
                                                 a file: its brief; a target or unique symbol name: its context
                                                 (deep adds refs and deps); a name or literal: matches with the best
                                                 ones' callers, callees and effects; a description: also the repo map
                                                 around them; data.route says how; fits the budget
                                                 (default 2048 brief, 6144 deep)
  query callers|callees <target> [--depth n]     Transitive callers or callees, across services
  query symbol <text> [--limit n]                Find symbols by name or path
  query path <from-target> <to-target>           Shortest call path
  slice <target> [--forward|--backward|--intra] [--effects] [--depth n]
                                                 forward: call paths to side effects (--effects adds statement slices)
                                                 backward: callers up to entry points
                                                 intra: statement slice of the calls on a <relpath>:<line> target
  context <target> [--brief]                     Source, callers, callees, effects and flow map of a target; --brief:
                                                 what to know before changing it (guards, link confidence, effects,
                                                 entry points, tests, peers, impact, unknowns) under one budget
  refs <target> [--kind call|read|write|type|import|all]
                                                 Every reference to a symbol, grouped by file: calls (also through the
                                                 interface members it implements), reads (a function read where a
                                                 route or queue registers it, or as a value), writes, type names,
                                                 imports
  outline <file>                                 Symbols of code; headings of markdown; keys of yaml/json (depth 2);
                                                 the first lines of other text
  show <target>[,<target>...]                    Numbered lines of files, ranges (f:3-9,20-25), symbols (f:name),
                                                 markdown sections (f.md:Heading) and yaml/json keys (f.yaml:a.b)
  discover <query> [--in code|comments|strings|all] [--regex] [--scope path] [--embed ollama|openai]
                                                 Symbols by name, then file paths, then text in workspace files (a
                                                 target is that symbol alone; data.route says how);
                                                 --embed also ranks symbols by meaning against the vectors of skim
                                                 embed (sends the query; falls back to text when none are current)
  embed ollama|openai [--dry-run] [--max-requests n] [--max-tokens n]
                                                 Sends the redacted text of new or changed symbols to the embedding
                                                 endpoint (SKIM_EMBED_ENDPOINT, SKIM_EMBED_MODEL, SKIM_EMBED_API_KEY;
                                                 OPENAI_API_KEY only for api.openai.com) and keeps int8 vectors in
                                                 .skim/vectors.db (default 50 requests, 200000 tokens); another
                                                 model replaces them once complete; --dry-run writes nothing. Nothing
                                                 else reads them or sends anything
  terms                                          Domain terms declared in .skim-rules.yaml (terms: [{phrase, targets,
                                                 note}]) against the index: each target's symbol, or missing, stale
                                                 (renamed: candidates), ambiguous; shadowed when a symbol has the
                                                 phrase as its name (exact symbols win); exit 1 when any has a problem
  deps <file>                                    Imports, external modules and dependents of a file (any language)
  overview [--scope path]                        Languages, directories, entry points, most-imported modules and
                                                 side effects per project
  map [--focus target,...] [--budget n]          Files ranked by PageRank over references (toward the focus, else the
                                                 working-tree changes) with their top symbols' signatures, filled
                                                 in rank order up to the budget (default 1024 tokens)
  compare <target-a> <target-b>                  Signature, size, callers, callees and effects side by side
  reproduce <finding-id-prefix> [--out path] | --verify <path>
                                                 Fingerprint a current finding (rule, location, evidence hash, git
                                                 revision, config and source hashes; no source text or secret) to
                                                 .skim/findings/ or --out; --verify runs the static checks again:
                                                 reproduced (exit 0), different, gone or inconclusive (exit 1), with
                                                 the drift since (revision, config, sources)
  contract <target>                              Signature, entry points it is or that reach it, effects, callers,
                                                 dependencies, reaching tests, impact and what is unknown
  surface [--scope path]                         Per service: routes served and declared, routes called, topics,
                                                 tables, other entry points and what is unknown
  graph [--level symbol|module|project] [--format dot|mermaid|json] [--focus target] [--depth n]
                                                 Dependency graph (default: module level as a mermaid packet);
                                                 dot and mermaid print the bare diagram; --focus keeps nodes within
                                                 --depth hops (default 2) of a symbol, file or project
  blast [--base <ref>] [--head <ref>] [--format text|json|markdown]
                                                 Blast radius of a change (exit 0 SAFE, 1 WATCH, 2 BREAKING, 3 failure)
                                                 and what it lost: exported symbols, re-exports, entry points, effects;
                                                 an exported symbol lost or changed without a known user is WATCH
                                                 base: merge-base with origin/main, else main, else HEAD~1
                                                 head: the working tree unless given
  review [--staged|--all] [--format text|json|markdown]
                                                 Changed symbols, untracked-file outlines, blast radius and findings
                                                 introduced or resolved; default: working tree (staged, unstaged and
                                                 untracked) against HEAD; --staged: the git index against HEAD;
                                                 --all: the working tree against the blast base (exit as blast, at
                                                 least 1 with an introduced error finding; 3 failure)
  check [--format text|json|markdown|sarif] [--rule id] [--new-since <ref>] [--all]
        [--owner <owner>] [--min-risk n]         Run every rule; open findings sorted by risk (0-100), each with its
                                                 owner (CODEOWNERS, else git blame); --all adds triaged findings; exit
                                                 0 no open error finding, 1 open error findings, 3 failure;
                                                 --new-since reports only findings absent at <ref>;
                                                 --system1 <jev|subq|openai> adds a model verdict beside each finding
                                                 (advice only: same findings, risk and exit code)
  ask <target>... --system1 <jev|subq|openai> --questions <json> [--dry-run] [--max-requests n]
      [--max-tokens n]                           Ask a decision model predicate or choice questions about symbols or
                                                 line spans, one request per target; endpoint, model and key only from
                                                 the environment (SKIM_SYSTEM1_ENDPOINT, SKIM_SYSTEM1_MODEL,
                                                 SUBQ_API_KEY, OPENAI_API_KEY or SKIM_SYSTEM1_API_KEY); secrets
                                                 redacted; --dry-run prints the payloads and sends nothing; exit 1 when
                                                 a request failed
  triage <id-prefix> <status> [--note text] [--by name]
                                                 Record a decision on a finding in .skim-triage.yaml (commit it);
                                                 status: false-positive, accepted-risk, wont-fix, fixed, or open to
                                                 remove the entry
  radar [outliers|peers|hygiene|complexity] [--scope path] [--goal text [--limit n]]
        [--system1 <jev|subq|openai> [--dry-run]]
                                                 Peer differences from the indexed facts (offline), within groups of
                                                 handlers of one entry-point kind, overrides of one method, a
                                                 package's exports of one contract (TS/JS, Go, Python) or the
                                                 commands a bin switch, Commander, yargs or a dispatch map binds:
                                                 outliers (missing or late leading call, a call option or guard the
                                                 peers have, a missing call, a rare effect), peers (groups and their
                                                 norms), hygiene (functions with one body apart from name, comments and
                                                 layout), complexity (measured, most called, import hubs); each with
                                                 support k of n, counterexamples, confidence and source lines; statistical
                                                 anomalies, never check findings or gates; --system1 (outliers only)
                                                 adds a model verdict beside each anomaly (advice only; exit 1 when a
                                                 request failed); --goal ranks the view's candidates offline by the
                                                 goal's words in each claim or member (BM25, call-graph prior), only
                                                 those an entry point (in a library: its exported API) reaches,
                                                 best --limit (10, at most 50), with
                                                 radar's own rank beside each; incidental and unreached matches are
                                                 listed apart; with --system1, the shown ones are reordered by
                                                 P(relevant)
  radar siblings <target> [--scope path]         Sibling propagation from an exemplar you confirmed (offline): the
                                                 other members of each of its peer groups or of a project wrapper
                                                 that lack or break one of its verified properties (a call, the call
                                                 it leads with, a guard or option of a call, the wrapper, an effect
                                                 it reaches), each with its status (inconclusive when the sibling's
                                                 unresolved calls may hide it), the sibling's verified source and the
                                                 exemplar's line; siblings keeping every property are listed, and
                                                 apart from them those with no divergence but a property not read;
                                                 hypotheses, never check findings or gates
  radar change [--base <ref>] [--head <ref>] [--scope path] [--system1 <jev|subq|openai> [--dry-run]]
                                                 Design-review candidates of one change (base: merge-base with
                                                 origin/main, else main, else HEAD~1; head: the working tree): guard
                                                 words added near calls of an unchanged symbol, compatibility shims, schema
                                                 version bumps without a schema change, old and new paths side by side,
                                                 layers over unchanged code, machinery for an unchosen guarantee,
                                                 one-implementation abstractions, swallowed errors; each with facts,
                                                 lines, project context (radar.change in .skim-rules.yaml) and
                                                 uncertainty; never findings or gates; --system1 asks each check's
                                                 question (advice only; exit 1 when a request failed)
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
  watch [--interval ms]                          Reindex on filesystem events and reconcile every interval
                                                 (default 10000 ms, min 100); logs to stderr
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
  telemetry [status|on|off|clear]                Local usage records you opt into (off by default; CLI only): per
                                                 command or MCP tool call the command name, outcome, exit code,
                                                 duration, output tokens and a project pseudonym, never arguments,
                                                 paths or source; kept 30 days in $XDG_STATE_HOME/skim (else
                                                 ~/.local/state/skim), never sent; off keeps the records, clear
                                                 deletes them

Targets: <relpath>:<qualifiedName>, <relpath>:<line> or <relpath>:<start>-<end>; also a file, a name or qualified
name one symbol has, <relpath>:<name> naming one symbol of the file, a declared term, or a name one symbol has
without its diacritics (several matches list their targets)

Global options:
  --root <dir>   Project root (default: cwd)
  --json         JSON output: { title, confidence, caveats, next, citations, claims, data }
  --budget <n>   Compact text and --json output to n tokens (UTF-16 units/4 of all stdout; at least 50), keeping
                 required evidence; --json is printed compact when indented it would not fit
"#;

/// The help of one command: its lines of USAGE (every form, e.g. radar and radar change), then targets and global
/// options. None for an unknown command.
pub fn command_help(command: &str) -> Option<String> {
    let commands = USAGE.split("\nCommands:\n").nth(1)?.split("\n\n").next()?;
    let mut out = String::new();
    let mut keep = false;
    for line in commands.lines() {
        let starts = line.starts_with("  ") && !line.starts_with("   ");
        if starts {
            keep = line[2..].split(' ').next() == Some(command);
        }
        if keep {
            out.push_str(line);
            out.push('\n');
        }
    }
    if out.is_empty() {
        return None;
    }
    let tail = USAGE.split("\n\nTargets: ").nth(1).unwrap_or("");
    Some(format!(
        "Usage: skim {command} [options]\n\n{out}\nTargets: {tail}"
    ))
}

/// The command names, in USAGE order.
pub fn command_names() -> Vec<&'static str> {
    let commands = USAGE
        .split("\nCommands:\n")
        .nth(1)
        .and_then(|c| c.split("\n\n").next())
        .unwrap_or("");
    let mut out: Vec<&str> = Vec::new();
    for line in commands.lines() {
        if line.starts_with("  ")
            && !line.starts_with("   ")
            && let Some(name) = line[2..].split(' ').next()
            && !out.contains(&name)
        {
            out.push(name);
        }
    }
    out
}

/// What a usage error prints after its message: the command's help, or for an unknown or missing command the command
/// names and the closest one.
pub fn recovery(command: Option<&str>) -> String {
    if let Some(help) = command.and_then(command_help) {
        return help;
    }
    let names = command_names();
    let closest = command.and_then(|c| {
        names
            .iter()
            .map(|n| (crate::slice::target::edit_distance(c, n), *n))
            .filter(|(d, _)| *d <= 2)
            .min()
            .map(|(_, n)| n)
    });
    format!(
        "Usage: skim <command> [options]\n{}Commands: {}\nskim help <command> or skim <command> --help shows one command; skim help or skim --help shows all\n",
        closest.map_or(String::new(), |n| format!("Did you mean: skim {n}\n")),
        names.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_has_its_own_bounded_help() {
        let names = command_names();
        assert_eq!(names.len(), 35, "{names:?}");
        for n in &names {
            let h = command_help(n).unwrap();
            assert!(h.len() < USAGE.len() / 3, "{n}: {} bytes", h.len());
            assert!(h.contains(&format!("\n  {n}")), "{n}");
            assert!(h.contains("Global options:"), "{n}");
        }
        let radar = command_help("radar").unwrap();
        assert!(
            radar.contains("  radar change ")
                && radar.contains("  radar [outliers")
                && radar.contains("  radar siblings <target>")
        );
        assert!(!radar.contains("  audit"));
        let query = command_help("query").unwrap();
        assert_eq!(query.matches("\n  query ").count(), 3, "{query}");
        assert_eq!(command_help("bogus"), None);
        assert!(recovery(Some("contxt")).contains("Did you mean: skim context\n"));
        assert!(!recovery(Some("zzzzzzzz")).contains("Did you mean"));
    }
}
