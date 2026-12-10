# skim

Local-first code intelligence for TypeScript and JavaScript repositories. skim indexes a project with
the TypeScript compiler into an SQLite fact graph (`.skim/skim.db`: symbols, calls, imports, side
effects, entry points) and answers questions from it: program slices, blast radius of a change,
architecture and idempotency rules, and an optional decision model that judges findings. It runs as a CLI and as
an MCP server for coding agents.

## Install

Requires [Bun](https://bun.sh) 1.4+.

```sh
bun install
bun link            # puts `skim` on PATH; or run `bun src/cli.ts <command>`
```

## Commands

```text
skim index [path]                               index incrementally (only changed files and their dependents)
skim query symbol <text>                        find symbols
skim query callers|callees <target> [--depth n] transitive callers or callees
skim query path <from> <to>                     shortest call path
skim outline <file>                             symbols of a file with entry points and effects
skim context <target>                           source, flow map, callers, callees and effects
skim slice <target> --forward [--effects]       call paths from the target to side effects
skim slice <target> --backward                  callers up to entry points
skim slice <file>:<line> --intra                statement slice of the calls on a line
skim blast [--base ref] [--head ref]            SAFE (exit 0), WATCH (1), BREAKING (2); failures exit 3
skim check [--format text|json|sarif] [--rule id] [--hide-rejected]
                                                exit 0 no error finding, 1 error findings, 3 failure
skim guide                                      which command answers which question
skim mcp                                        stdio MCP server
```

Targets are `<relpath>:<qualifiedName>` (`src/db.ts:saveOrder`, `src/a.ts:Class.method`),
`<relpath>:<line>` or `<relpath>:<start>-<end>`. Global options: `--root <dir>`, `--json`
(`{ title, confidence, caveats, next, data }`) and `--budget <tokens>` to compact text output.
Read commands re-index changed files first.

Rules live in `.skim-rules.yaml` at the project root; paths are regular expressions over root-relative
paths. Without the file, the cycle (warning) and idempotency (error) checks run:

```yaml
forbidden:
  - name: ui-not-to-db
    severity: error
    from: { path: "^src/ui/" }
    to: { path: "^src/db\\.ts$" }       # or { package: "pg" }
noCircular:
  severity: warning                   # null disables the cycle check
layers:                               # top to bottom: a lower layer must not import a higher one
  - { name: ui, path: "^src/ui/" }
  - { name: api, path: "^src/routes/" }
  - { name: domain, path: "^src/domain/" }
layerSeverity: error
idempotency:
  enabled: true
  severity: error
  extraGuards: ["isDuplicate"]        # patterns for project dedupe code on the path to a write
```

## MCP

```json
{
  "mcpServers": {
    "skim": { "command": "skim", "args": ["mcp", "--root", "/path/to/repo"] }
  }
}
```

Tools: `skim_guide`, `skim_index`, `skim_symbol_search`, `skim_outline`, `skim_context`,
`skim_callers`, `skim_callees`, `skim_path`, `skim_slice`, `skim_blast`, `skim_check`. Read tools accept
`budget` and return text plus structured content with confidence, caveats and next calls. `skim_check`
asks the decision model too when it is enabled; a decision failure is a tool error.

## Decision model (opt-in)

By default skim is fully static and makes no network calls. To have `skim check` (and `skim_check`)
judge each finding, enable a System One decision model in `.skim-rules.yaml`. skim speaks the Jev wire
API: `POST <endpoint>/v1/systemone` with typed questions, answered with calibrated probabilities and no
text generation. Any Jev-compatible server works, e.g. jevos or OpenJev.

```yaml
decision:
  enabled: true                     # default false
  endpoint: http://127.0.0.1:8017   # server root; skim appends /v1/systemone
  model: jev-latest
  confirmAbove: 0.7                 # P(real) >= confirmAbove -> confirmed
  rejectBelow: 0.3                  # P(real) <= rejectBelow -> rejected; in between -> uncertain
  concurrency: 4
  timeoutMs: 30000
```

A bearer key, if the server needs one, comes from the environment only: `SKIM_DECISION_API_KEY`.

For each finding skim sends the rule and its evidence (path, statement slices, conditions, source of
the functions on the path) as the request state and asks one `noul` question: P(the finding is a real
problem rather than a false positive). The verdict is stored with that probability and reused until the
evidence, the question or the model changes, so re-running `check` on unchanged code makes no
requests. `--hide-rejected` hides rejected findings; it has no effect while the model is off. If any
request fails (network error, non-2xx answer, unexpected body), `check` exits 3 with the endpoint in
the message; no verdict is made up.

The verdict columns changed without a schema version bump (skim is pre-launch): delete an existing
`.skim` directory and re-run `skim index`.
