# h-contract-surface: a symbol's contract and the service surface

## Contract
- Both views are read from facts the index already has: symbols, routes (handlers and openapi declarations), services, edges (calls, calls-route, publishes-to), effects and entry points. No new analyzer, no schema change (SQLite v1 stays), no network.
- `skim contract <target>` / `skim_trace mode=contract target=<t>` (crates/skim/src/nav/contract.rs). The target is resolved by the shared resolver. Sections:
  - Symbol: kind, exported, lines, service, signature, decorators, own entry points.
  - Impact: transitive callers (default depth, across route and topic links), their files, other services, and entry points reaching it.
  - Effects: own and transitive with the call path, and the not-idempotent count.
  - Entry points reaching it, direct callers, calls (project symbols, with the link kind when crossing a service), external modules.
  - Tests: callers whose file matches `testFiles`. When any are listed, the section title (JSON: `tests.note`) says that reaching the symbol is no proof they would fail if it broke; `skim context --brief` takes the section over.
  - Unknown: unresolved calls, effects whose target is not read from source, and tests when no indexed file matches `testFiles` (unknown, not "none").
- `skim surface [--scope dir]` / `skim_trace mode=surface [target=dir]` (crates/skim/src/nav/surface.rs). Per service (or the root project when there are none):
  - serves: one row per method and path, with its handlers, where an API spec declares it and whether it is deprecated;
  - calls routes: calls-route edges with confidence and line;
  - topics: published and consumed, each with its linked counterparts;
  - tables: db effects by table with operations and call-site count;
  - other entry points.
  - Unknown: a declared route with no handler, a topic with no consumer or no publisher, an http call no route matches, and a topic or table not read from source.
- Absent is said as absent ("none indexed"); unknown is listed with where it points. Each list holds at most 20 items with "N more not listed"; data is `{total, items}`. `--budget` compacts both views like every packet.
- MCP keeps exactly ten tools: both are modes of `skim_trace`. Next steps `contract` and `surface` render per surface (CLI command, or `skim_trace` with the mode).
- Not covered: findings (check rates them), runtime behaviour, request/response schemas beyond what openapi declarations index (method, path, deprecated).

## Evidence (2026-12-19)
- Tests: crates/skim/tests/contract_surface.rs runs on the two-service fixture test/fixtures/workspace. It covers routes served and declared, a deprecated declared route with no handler, cross-service route calls, an http call with no matching route, topics with counterparts and without (written by the test), a dynamic topic, tables, scope, budget, effects/entry points/callers/impact across services, tests unknown vs reaching, external modules, a bad target, and the same title, caveats and data through the CLI and MCP.
- Agent bench: four tasks on that fixture (cli-contract, cli-surface-unknown, mcp-surface-calls, mcp-contract) in bench/agent/tasks.json; a task's `fixture` names its repository. Results are in target/arch/full/evidence/g-bench/h-{s6,cand2}.json (3 reps, both repeatable). s6 gets 13/19 useful, candidate 19/19. The four new tasks: s6 0/4 (unknown command or mode), candidate 4/4 on the first call. Totals: calls 48 vs 25, invalid 21 vs 7, tokens 10411 vs 3746. h-cand.json is a failed run (relative binary path, 6 harness errors) and is kept as a record.
