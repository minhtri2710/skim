# Capability Map: skim A–N (plan-mxswd3vm)

One Rust executable, offline static analysis by default, SQLite FTS5 index (schema v1, fail closed), ten MCP tools.
Each id has one spec in docs/specs/<id>.md; the map is the index of what exists. Dependencies point one way.

| Module id | Responsibility | Depends on |
| --- | --- | --- |
| a-testing | Generated action sequences against real skim: fresh-vs-incremental oracle, controlled time/order, faults for index, session and watcher; replayable traces | — |
| b-outliers | radar outliers/peers/hygiene/complexity from indexed facts with denominators, support, counterexamples and confidence | a-testing |
| c-decisions | the one decision owner: per-invocation consent (--system1), trusted endpoint outside the repo, Jev and verified Decisions providers, batching, caps, cache identity, provenance | — |
| d-goal-rank | radar rank by goal: BM25, graph and structural filters, optional System-1 rerank of bounded evidence | c-decisions |
| e-change-radar | diff/history radar over git/review/blast: eight change checks as evidence-backed candidates | c-decisions |
| f-targets-help | universal target resolution for CLI and MCP; per-command help and dense error recovery | — |
| g-agent-bench | offline deterministic agent-friction benchmark (replay, not live claims) | f-targets-help |
| h-contract-surface | symbol contract and system surface views from existing facts | f-targets-help, g-agent-bench |
| i-replay | failure identity, shrinking, bounded replay artifacts; static finding fingerprints with drift detection | a-testing |
| j-modularity | Cargo crates at proven pure-core/host seams, one binary, acyclic | b-outliers … i-replay |
| k-telemetry | opt-in local telemetry.db, allowlisted metadata, 30-day retention | — |
| l-embeddings | consented local/remote embeddings, vectors.db, RRF fusion with lexical/graph | c-decisions, d-goal-rank |
| m-cited-evidence | hash-verified citations, claim support, evidence kept under a budget, MCP reuse as references and deltas | f-targets-help |
| n-loss-report | what a change lost, moved or left unclear, in blast, review, ci, report and skim_review | e-change-radar |

Build order: a-testing → b-outliers → c-decisions → d-goal-rank → e-change-radar → f-targets-help → g-agent-bench →
h-contract-surface → i-replay → j-modularity → k-telemetry → l-embeddings → m-cited-evidence → n-loss-report

Shared contracts scheduled once before their consumers: the consent and trusted-endpoint owner (c-decisions) before
d-goal-rank, e-change-radar and l-embeddings; the action trace (a-testing) before i-replay; the benchmark task format
(g-agent-bench) before h-contract-surface.
