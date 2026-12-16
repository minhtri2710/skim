# Benchmark: skim against semgrep, dependency-cruiser, knip, codegraph and srcwalk

Measured on 2026-12-11 with `bun run bench <work-dir> --reps 3`. Raw numbers are in
[bench/results/summary.json](../bench/results/summary.json), the hand review in
[bench/results/review.json](../bench/results/review.json), and the skim defects it found in
[bench/results/skim-defects.md](../bench/results/skim-defects.md). The harness is in [bench/](../bench).

Short version: on the seeded corpus skim scores best in every category, but skim's own authors wrote that corpus.
On the OWASP Benchmark (independent ground truth, Java), skim loses clearly to semgrep: it finds few of the
vulnerable cases (TPR 0.06 to 0.14 where it has rules, 0 for path traversal and XSS). Semgrep finds most of them
but also flags most of the safe cases. On a 2,836-file TypeScript repo skim's cold `check` takes 43 s and
2.8 GB RSS. skim indexed none of the files of one of the six real repos (a tsconfig with project references).

Those results are for 488b450. After the fixes in [skim-defects.md](../bench/results/skim-defects.md), skim was
re-measured at c319a90 (see "Re-run after the fixes" below). It now reports every vulnerable OWASP Benchmark case
in the four CWEs with no false positives (a result that reflects the Benchmark's small set of idioms; read the
caveat there). The cold check on the Benchmark went from 548 s to 50 s, and ts-realworld is indexed. ts-outline's
cold check remains 38 to 49 s at 2.6 GB. A third run at ac605ca ("Re-run after field taint, deeper languages and
dependency rules" below) keeps those scores, finds the idempotency case without `node_modules`, and brings
ts-outline's cold peak RSS to 2.1 GB, still the highest of all tools. A fourth run at b36cfd1 ("Re-run after the
check cache" below) reports the same findings and scores; warm checks fall to 0.3 to 2.1 s and at most 0.89 GB
(ts-outline 21.9 s to 1.3 s, 2.68 to 0.82 GB). Cold checks are unchanged in kind: ts-outline still takes 40 s and
2.3 GB.

## Setup

- Machine: Apple M2, 8 cores, 24 GB, macOS 27.2.1. Bun 1.4.4, Node v26.13.0.
- Tools, all installed into a temporary directory (npm with `--ignore-scripts`, semgrep in a uv venv, srcwalk with
  `cargo install --locked`), `HOME` pointed at a temporary directory, telemetry and metrics off:

| tool | version | run as |
| --- | --- | --- |
| skim | 0.1.0 at 488b450, compiled with `bun build --compile` | `skim check --format json`; `skim index`, `skim query callers|callees --depth 1 --json` |
| semgrep | 1.189.0 | `semgrep scan --config p/default --config p/owasp-top-ten --json --metrics off`; the two registry packs were downloaded once and pinned as files (sha256 43b45d87… and 98351376…) |
| dependency-cruiser | 18.9.1 (typescript 6.0.3, as 18.9.1 does not support TypeScript 7) | `depcruise` with the config `--init` generates (no-circular, no-orphans, not-to-dev-dep); a layer rule for the architecture corpus |
| knip | 6.55.0 (typescript 7.0.2) | `knip --reporter json` with no config (its default), plus `knip --include cycles` |
| codegraph (@colbymchenry/codegraph) | 1.6.7 | `codegraph index`; `codegraph callers|callees <name> -f <file> --json --limit 1000` |
| srcwalk | 1.8.1 | `srcwalk trace callers|callees <file>:<symbol> --no-budget`, following its `--offset` pages |

- Real repositories, shallow clones at pinned commits; none was installed or built:

| name | repository | commit | files |
| --- | --- | --- | --- |
| ts-realworld | gothinkster/node-express-realworld-example-app | 30b68e1e | 67 |
| ts-outline | outline/outline | 2ef4c1b2 | 2,836 |
| py-fastapi-template | fastapi/full-stack-fastapi-template | a79cf1cd | 254 |
| go-gin-realworld | gothinkster/golang-gin-realworld-example-app | de2be2ab | 41 |
| java-petclinic | spring-projects/spring-petclinic | 1a87d298 | 134 |
| java-owasp-benchmark | OWASP-Benchmark/BenchmarkJava | 1357c9b0 | 5,727 |

## Method

- Corpus ([bench/corpus](../bench/corpus)): small projects with 61 labelled findings and 40 call edges in
  [expected.json](../bench/corpus/expected.json). It covers taint in TypeScript, Python, Go and Java (same-function
  and cross-function flows, with sanitized negatives), layer and dev-dependency rules and a cycle, unused files,
  exports, dependencies and members, idempotency, and call edges through aliased imports, typed receivers and
  interface dispatch. A finding matches if it is in the same file and within 2 lines of the expected line or of a
  listed alternative line (for example the string-building line of a cross-function flow). Each tool is scored only
  on the categories it implements (`inScope`); a category with no rule in a tool is not counted against it.
- OWASP Benchmark 1.2: every tool's findings are mapped to test cases by file, and each case is scored against
  `expectedresults-1.2.csv` for CWE 89, 78, 79 and 22. Score = TPR - FPR (the Benchmark's own metric; 0 is
  random guessing).
- Real repos: no ground truth. The harness reports finding counts and pairwise agreement (Jaccard on file and line
  within 2) per category, and 20 deterministically sampled non-test functions per repo for the call graph, compared
  as sets of calling functions.
- Hand review: `bun run bench:sample` picks up to 15 findings per repo, category and bucket ("only one tool reports
  it" and "another tool reports it, skim does not"), in hash order. Each of the 152 was read in the source and
  labelled TP or FP with a reason.
- Performance: one cold run (no cache: skim's `.skim`, codegraph's `.codegraph` and semgrep's cache removed)
  and three warm runs, median reported; wall time and peak RSS from `/usr/bin/time -l`; 10-minute cap per run.
  Nothing timed out or crashed.

## Fairness and limits

- The corpus was written by skim's authors while knowing skim's rules. Treat its scores as a check that each
  tool handles the listed cases, not as a ranking. OWASP Benchmark is the only independent ground truth here, and it
  is Java only.
- No dependencies were installed, so knip could not load `jest.config.ts`, `vite.config.mts` or
  `vitest.config.mts` on the real TS repos (exit 2, "Cannot find module"). Its plugins then do not know test files,
  setup files or path aliases. Most of its unused-file findings on real repos are false for that reason (see the hand
  review). dependency-cruiser also resolves less without `node_modules`. skim's idempotency rule needs
  `@types/express` (skim defect #5). An installed checkout would favour all three.
- semgrep OSS taint is intraprocedural by design; cross-function flows need Semgrep Pro, which was not tested.
- srcwalk has no JSON output; its text output was parsed. It matches call sites by name and says so in its output.
- skim was built from the commit under test; skim's `src/` and rules were not changed for the first run. The
  re-run measures skim after fixing the defects that run found, so its corpus and Benchmark scores are no longer
  blind: the fixes were made knowing these cases (no case names or patterns are in skim's rules).

## Results

### Corpus (authored by skim's authors)

| tool | category | TP | FP | FN | precision | recall | F1 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| skim | taint | 16 | 2 | 0 | 0.889 | 1.000 | 0.941 |
| semgrep | taint | 8 | 2 | 8 | 0.800 | 0.500 | 0.615 |
| skim | architecture | 4 | 0 | 0 | 1.000 | 1.000 | 1.000 |
| dependency-cruiser | architecture | 3 | 0 | 1 | 1.000 | 0.750 | 0.857 |
| knip | architecture (cycles only) | 1 | 0 | 0 | 1.000 | 1.000 | 1.000 |
| skim | unused | 3 | 0 | 2 | 1.000 | 0.600 | 0.750 |
| knip | unused | 4 | 0 | 0 | 1.000 | 1.000 | 1.000 |
| dependency-cruiser | unused (files only) | 1 | 0 | 0 | 1.000 | 1.000 | 1.000 |
| skim | idempotency | 0 | 0 | 1 | - | 0.000 | - |
| skim | call graph (edges, both directions) | 54 | 0 | 2 | 1.000 | 0.964 | 0.982 |
| codegraph | call graph | 40 | 0 | 16 | 1.000 | 0.714 | 0.833 |
| srcwalk | call graph | 34 | 14 | 22 | 0.708 | 0.607 | 0.654 |

- Taint: skim's 2 FPs are argument-vector spawns (`exec.Command("ping", …, host)` in Go,
  `new ProcessBuilder("ping", …, host)` in Java; defect #3). Semgrep missed all four TypeScript cases (Express
  handlers with `db.query` and `exec` on string concatenation are not matched by `p/default` and
  `p/owasp-top-ten`), and 4 of the 6 cross-function cases in the other languages. Its 2 FPs are
  `shlex.quote`-sanitized and `strconv.Atoi`-sanitized shell input.
- Architecture: dependency-cruiser missed the dev-dependency import (`chalk` from `src/`): the generated
  `not-to-dev-dep` rule needs `chalk` resolved in `node_modules`.
- Unused: knip found everything in scope. skim missed `Calculator.reset` and `Color.Blue` (defect #4: members of
  classes reachable from `package.json` `main` are treated as public API).
- Idempotency: only skim has this rule; it missed the one positive without `@types/express` (defect #5).
- Call graph by edge kind (TP/FN): interface dispatch skim 22/2, codegraph 8/16, srcwalk 15/9; aliased imports skim
  8/0, codegraph 8/0, srcwalk 2/6; typed receivers skim 24/0, codegraph 24/0, srcwalk 17/7 with 14 FPs (same-name
  methods on other types). skim's 2 misses are callers of the TypeScript interface method `Notifier.send`, which
  skim cannot address (defect #2).

### OWASP Benchmark 1.2 (independent ground truth)

| CWE | tool | TP | FN | FP | TN | TPR | FPR | score |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 89 SQL injection | semgrep | 253 | 19 | 170 | 62 | 0.930 | 0.733 | 0.197 |
| 89 SQL injection | skim | 39 | 233 | 26 | 206 | 0.143 | 0.112 | 0.031 |
| 78 command injection | semgrep | 117 | 9 | 109 | 16 | 0.929 | 0.872 | 0.057 |
| 78 command injection | skim | 7 | 119 | 2 | 123 | 0.056 | 0.016 | 0.040 |
| 79 XSS | semgrep | 202 | 44 | 108 | 101 | 0.821 | 0.517 | 0.304 |
| 79 XSS | skim | 0 | 246 | 0 | 209 | 0 | 0 | 0 (no Java XSS sinks) |
| 22 path traversal | semgrep | 120 | 13 | 106 | 29 | 0.902 | 0.785 | 0.117 |
| 22 path traversal | skim | 0 | 133 | 0 | 135 | 0 | 0 | 0 |

semgrep wins on every CWE. Both tools score close to random on command injection and path traversal: semgrep
because it flags most safe cases too, skim because it flags almost nothing. skim's misses trace to specific sink and
propagation gaps (`prepareCall`, fully qualified `new java.io.File`, `List` arguments to `ProcessBuilder`,
single-string `Runtime.exec`; defect #6), not to the Benchmark's harder cases.

### Real repositories: agreement

No ground truth; the hand review below says who was right in the sampled disagreements.

- ts-realworld: skim indexed 0 of the TypeScript files (defect #1), so its 34 unused-dependency findings are wrong
  and it has no call graph. knip and dependency-cruiser both report the one cycle (type-only; skim ignores type-only
  cycles, defect #7).
- ts-outline: skim reports 10 cycles as strongly connected components (largest 104 files); dependency-cruiser
  reports 747 cyclic edges. The same files are involved; the formats differ, so Jaccard is 0.013. Unused: knip
  2,921 findings (mostly unused files from unloaded configs), skim 610, dependency-cruiser 68; pairwise Jaccard
  0.03 to 0.07. Taint: semgrep 21, skim 5 (open redirects), no overlap.
- py-fastapi-template, go-gin-realworld, java-petclinic: no taint findings from skim; semgrep 1 (a Jinja2 render,
  FP on review) and none in the others.
- OWASP Benchmark: semgrep 1,518 taint findings, skim 74; 72 shared.

Call graph, mean Jaccard of the calling-function sets over 20 sampled functions (identical sets in brackets):

| repo | skim / codegraph | skim / srcwalk | codegraph / srcwalk |
| --- | --- | --- | --- |
| ts-outline | 0.526 (8) | 0.555 (8) | 0.503 (9) |
| py-fastapi-template | 0.750 (15) | 0.400 (8) | 0.600 (12) |
| go-gin-realworld | 0.800 (16) | 0.535 (10) | 0.735 (14) |
| java-petclinic | 0.570 (9) | 0.511 (7) | 0.859 (13) |
| ts-realworld | not comparable: skim indexed no files | | |

Reading every disagreement: srcwalk's extra callers are mostly same-name calls on other types (for example 90
callers of `EmptyTrashTask.perform`). codegraph finds callers skim misses: JSX renders of a component wrapped in
`observer()`, calls through base-class members, the `findAll(Pageable)` overload, and test calls in Java's
`src/test/java` (skim does not resolve same-package types across source roots, defect #8). That last one explains
most of the java-petclinic gap. skim adds route and handler registrations as callers (`r.GET("/", handler)` in Go,
FastAPI decorators) that the other tools do not count as calls.

### Hand review (152 sampled findings)

| bucket | tool | TP | FP |
| --- | --- | --- | --- |
| only one tool reports it | dependency-cruiser | 15 | 0 |
| only one tool reports it | semgrep | 7 | 20 |
| only one tool reports it | skim | 3 | 12 |
| only one tool reports it | knip | 0 | 19 |
| another tool reports it, skim does not | dependency-cruiser | 16 | 2 |
| another tool reports it, skim does not | semgrep | 7 | 24 |
| another tool reports it, skim does not | knip | 1 | 26 |

- dependency-cruiser's cycle edges on ts-outline are real; skim reports the same cycles, but as one finding per
  component at a different line, so they did not match by location. Not a skim miss, but skim gives one location
  per component where dependency-cruiser gives every edge.
- semgrep's real-repo XSS and path findings were false on review (`dangerouslySetInnerHTML` of server-rendered
  email HTML, `escape()`d values, `path.join` in a build script). Its 7 TPs per bucket are all OWASP cases.
- skim's 12 FPs: 9 are ts-realworld dependencies reported unused because no file was indexed (defect #1), and
  the open redirects on ts-outline go to fixed or server-built URLs.
- knip's FPs: test files and setup files (jest plugin not loaded), path aliases and dynamic imports not resolved,
  sequelize migrations loaded at runtime.

### Performance

Wall time (cold / warm median) and peak RSS of the main command per repo:

| repo | skim check | semgrep scan | codegraph index | dependency-cruiser | knip |
| --- | --- | --- | --- | --- | --- |
| ts-realworld | 0.8 s / 0.6 s, 0.26 GB | 10.9 s / 10.1 s, 0.33 GB | 2.9 s / 0.5 s, 0.22 GB | 0.6 s / 0.3 s, 0.17 GB | 0.6 s / 0.3 s (exit 2) |
| ts-outline | 43.1 s / 16.8 s, 2.84 GB | 65.0 s / 103.9 s, 0.46 GB | 8.8 s / 0.7 s, 1.42 GB | 2.8 s / 2.6 s, 0.65 GB | 0.5 s / 0.3 s (exit 2) |
| py-fastapi-template | 2.5 s / 1.2 s, 0.69 GB | 9.3 s / 8.7 s, 0.34 GB | 1.2 s / 0.4 s, 0.34 GB | | |
| go-gin-realworld | 1.6 s / 0.9 s, 0.59 GB | 8.5 s / 8.7 s, 0.31 GB | 0.9 s / 0.3 s, 0.22 GB | | |
| java-petclinic | 1.1 s / 0.7 s, 0.52 GB | 10.8 s / 10.1 s, 0.33 GB | 1.0 s / 0.4 s, 0.25 GB | | |
| java-owasp-benchmark | 548.4 s / 45.4 s, 1.87 GB | 94.3 s / 103.0 s, 0.52 GB | | | |

- skim's cold check on the OWASP Benchmark (2,740 Java test files) took 548 s in this run (411 s in an earlier
  run), 6 times semgrep, and close to the 10-minute cap. Warm runs reuse the index and take 45 s.
- skim uses the most memory on every repo; on ts-outline 2.8 GB against 0.5 GB for semgrep.
- skim and codegraph do different work: `skim check` builds the index and runs every rule; `codegraph index` only
  builds the graph. Compare `skim index` with `codegraph index` for indexing alone (corpus: 0.2 to 0.4 s cold
  against 0.4 to 0.9 s).
- Call-graph queries (median per query): skim 0.3 to 0.9 s, codegraph 0.11 to 0.13 s, srcwalk 0.02 to 0.09 s.
  skim refreshes its index before every read, which is most of the difference.
- knip's times on real repos are for a failed run (exit 2) and are not comparable.

## Where skim loses

At 488b450 (the items marked fixed were re-measured at c319a90):

- Java security on the OWASP Benchmark: semgrep has 6 to 9 times skim's recall; skim has no Java XSS rules and
  misses common Java sinks. Fixed.
- Repos whose root tsconfig only references other projects: skim analyses nothing and reports wrong unused
  dependencies. Fixed.
- Unused class and enum members in packages whose `main` points at source. Fixed for `"private": true` packages.
- Call-graph recall against codegraph on Java tests, JSX through HOC wrappers, inherited members and overloads.
  Fixed for the cases in skim-defects.md #8 and #9; java-petclinic agreement with codegraph rose from 0.570 to 0.787.
- Speed and memory on large repos: cold check is 9 minutes on the OWASP Benchmark, and peak RSS is the highest of
  all tools on every repo. Still true for memory on a cold run (ts-outline 2.6 GB at c319a90, 2.1 GB at ac605ca
  and 2.3 GB at b36cfd1, against 0.5 GB for semgrep); the Benchmark cold check is now 44 to 50 s. Warm checks
  (an unchanged repo) are fixed at b36cfd1: 2.1 s or less and 0.89 GB or less on every repo.
- Idempotency without installed type declarations (defect #5). Fixed in 2d324b3, measured at ac605ca.

## Re-run after the fixes (skim at c319a90)

skim was re-measured on 2026-12-11 with the same harness, machine, pinned repos and `--reps 3`, built with
`bun run build` from c319a90. The other tools were not re-run; their numbers above stand. The before column is
the run above (488b450); [summary.json](../bench/results/summary.json) keeps it under `skimRuns["488b450"]` and
this re-run under `skimRuns.c319a90`.

Corpus (skim only):

| category | before TP / FP / FN, F1 | after TP / FP / FN, F1 |
| --- | --- | --- |
| taint | 16 / 2 / 0, 0.941 | 16 / 0 / 0, 1.000 |
| architecture | 4 / 0 / 0, 1.000 | 4 / 0 / 0, 1.000 |
| unused | 3 / 0 / 2, 0.750 | 5 / 0 / 0, 1.000 |
| idempotency | 0 / 0 / 1, - | 0 / 0 / 1, - |
| call graph | 54 / 0 / 2, 0.982 | 56 / 0 / 0, 1.000 |

OWASP Benchmark 1.2 (skim only):

| CWE | before TP / FP, TPR / FPR | after TP / FP, TPR / FPR | after score |
| --- | --- | --- | --- |
| 89 SQL injection | 39 / 26, 0.143 / 0.112 | 272 / 0, 1.000 / 0.000 | 1.000 |
| 78 command injection | 7 / 2, 0.056 / 0.016 | 126 / 0, 1.000 / 0.000 | 1.000 |
| 79 XSS | 0 / 0, 0 / 0 | 246 / 0, 1.000 / 0.000 | 1.000 |
| 22 path traversal | 0 / 0, 0 / 0 | 133 / 0, 1.000 / 0.000 | 1.000 |

Read this with care. The Benchmark's safe cases come from a small set of idioms: a condition that is constant
(`(7 * 18) + num > 200`, a `switch` on `"ABC".charAt(1)`), a value put into and read back from a collection under
another key or index, and argument vectors without a shell. skim now models exactly those mechanisms in general
form: path-sensitive branches with constant folding, element-level tracking of lists, arrays and maps, and
an argument-vector rule. No test names or Benchmark patterns are in the rules. A perfect score here says skim
handles those idioms. It does not say skim finds every injection in real code, and the Benchmark has no
cases of the flows skim still cannot follow (reflection, values stored in fields, unknown library calls that
transform input).

Real repositories:

- ts-realworld: 36 TypeScript files indexed (before: 0). Unused dependencies 34 -> 21 (the 9 reviewed FPs are
  gone), plus 4 unused files and the type-only cycle. The harness samples only `function` and `method` symbols,
  and this repo's code is arrow functions and route handlers, so there is still no call-graph sample for it.
- Other finding counts are unchanged except ts-outline unused exports 304 -> 326 and unused class members 211 -> 251
  (interface members and getters are now symbols, defect #2 and #9c), and the OWASP Benchmark (taint above).

Call graph, mean Jaccard against the other tools' callers from the baseline run, on the samples both runs drew
(identical sets in brackets). ts-outline drew 19 of the same 20 functions:

| repo | skim / codegraph before | after | skim / srcwalk before | after |
| --- | --- | --- | --- | --- |
| ts-outline | 0.526 (8) | 0.482 (7) | 0.555 (8) | 0.386 (5) |
| py-fastapi-template | 0.750 (15) | 0.750 (15) | 0.400 (8) | 0.400 (8) |
| go-gin-realworld | 0.800 (16) | 0.800 (16) | 0.535 (10) | 0.535 (10) |
| java-petclinic | 0.570 (9) | 0.787 (13) | 0.511 (7) | 0.696 (11) |

- java-petclinic: skim now finds 65 of codegraph's 80 sampled callers (before 39), mostly test callers in
  `src/test/java` (defect #8).
- ts-outline: skim finds 27 of codegraph's 35 (before 25), but Jaccard drops because skim now reports 90 callers
  where it reported 37. 48 of the new ones are readers of the MobX getter `orderedData`, through
  `SharesStore.get` and the other base-class `Store` members that read it. Getter reads are calls (defect #9c), so
  these are real call edges. codegraph and srcwalk do not count property reads as calls.

Performance (skim check, cold / warm median, peak RSS cold):

| repo | before | after |
| --- | --- | --- |
| ts-realworld | 0.8 s / 0.6 s, 0.26 GB (0 files indexed) | 3.6 s / 0.8 s, 0.45 GB |
| ts-outline | 43.1 s / 16.8 s, 2.84 GB | 49.4 s / 18.9 s, 2.59 GB |
| py-fastapi-template | 2.5 s / 1.2 s, 0.69 GB | 4.2 s / 1.3 s, 0.66 GB |
| go-gin-realworld | 1.6 s / 0.9 s, 0.59 GB | 1.2 s / 0.8 s, 0.57 GB |
| java-petclinic | 1.1 s / 0.7 s, 0.52 GB | 1.0 s / 0.6 s, 0.52 GB |
| java-owasp-benchmark | 548.4 s / 45.4 s, 1.87 GB | 49.7 s / 22.1 s, 1.36 GB |

- The OWASP Benchmark cold check is 11 times faster (the package-level symbol index of e1b8693) and now faster
  than semgrep's 94 s. It also reports far more taint flows than before: 813 instead of 74.
- ts-outline: peak RSS fell by 0.25 GB (bounded tree cache). Wall time went up, though 2 earlier runs of the same
  commit took 38 s and 43 s, so on this machine the noise between runs is about as large as the change. ts-realworld
  is slower because it is now analysed at all.
- Call-graph queries, median per query: ts-outline 0.94 -> 0.46 s (RSS 0.54 -> 0.31 GB), py-fastapi-template
  0.34 -> 0.20 s, go-gin-realworld 0.45 -> 0.17 s, java-petclinic 0.35 -> 0.19 s. The corpus query that failed on
  `Notifier.send` now succeeds.

## Re-run after field taint, deeper languages and dependency rules (skim at ac605ca)

skim was re-measured on 2026-12-12 with the same harness, machine, pinned repos (fresh clones at the commits
above) and `--reps 3`, built with `bun run build` from ac605ca. The other tools were not re-run. In
[summary.json](../bench/results/summary.json), this run is `skimRuns.ac605ca`. The compiled binary and `bun src/cli.ts` reported the same
findings on every corpus target.

Corpus (skim only):

| category | 488b450 TP / FP / FN | c319a90 TP / FP / FN | ac605ca TP / FP / FN, F1 |
| --- | --- | --- | --- |
| taint | 16 / 2 / 0 | 16 / 0 / 0 | 16 / 0 / 0, 1.000 |
| architecture | 4 / 0 / 0 | 4 / 0 / 0 | 4 / 0 / 0, 1.000 |
| unused | 3 / 0 / 2 | 5 / 0 / 0 | 5 / 0 / 0, 1.000 |
| idempotency | 0 / 0 / 1 | 0 / 0 / 1 | 1 / 0 / 0, 1.000 |
| call graph | 54 / 0 / 2 | 56 / 0 / 0 | 56 / 0 / 0, 1.000 |

The idempotency positive is now found without `node_modules` or `@types/express` (defect #5, fixed in 2d324b3).

OWASP Benchmark 1.2: unchanged from c319a90, TPR 1.000 and FPR 0.000 on CWE 89, 78, 79 and 22 (272, 126, 246 and
133 true positives, no false positives). The caveat in the previous section still applies.

Real repositories, skim finding counts that changed from c319a90:

- go-gin-realworld: 38 `unused:export` (before: no findings). Go exports are now checked. Each one is an exported
  function or type that only its own package uses (for example `FindOneArticle`, called only in
  `articles/routers.go`), or that only the package's tests use (`RandString`, `VerifyTokenClaims`). These are
  true by the rule's definition: they could be unexported.
- py-fastapi-template: `unused:export` 60 -> 67. Python is now checked, and 7 of the findings are public functions
  and classes that only their own file uses (`get_db`, `get_current_user`, `UserBase` in `backend/app`).
- ts-realworld: unused files 4 -> 3.
- ts-outline, java-petclinic, java-owasp-benchmark: unchanged.

Call graph, mean Jaccard against the other tools' baseline callers: unchanged from c319a90 on every repo
(ts-outline 0.482 and 0.386 on the same 19 shared samples, py-fastapi-template 0.750 and 0.400, go-gin-realworld
0.800 and 0.535, java-petclinic 0.787 and 0.696; skim against codegraph and srcwalk).

Performance (skim check, cold / warm median, peak RSS cold):

| repo | 488b450 | c319a90 | ac605ca |
| --- | --- | --- | --- |
| ts-realworld | 0.8 s / 0.6 s, 0.26 GB | 3.6 s / 0.8 s, 0.45 GB | 1.1 s / 0.8 s, 0.46 GB |
| ts-outline | 43.1 s / 16.8 s, 2.84 GB | 49.4 s / 18.9 s, 2.59 GB | 47.2 s / 21.9 s, 2.11 GB |
| py-fastapi-template | 2.5 s / 1.2 s, 0.69 GB | 4.2 s / 1.3 s, 0.66 GB | 2.5 s / 1.1 s, 0.67 GB |
| go-gin-realworld | 1.6 s / 0.9 s, 0.59 GB | 1.2 s / 0.8 s, 0.57 GB | 1.2 s / 0.8 s, 0.60 GB |
| java-petclinic | 1.1 s / 0.7 s, 0.52 GB | 1.0 s / 0.6 s, 0.52 GB | 1.1 s / 0.7 s, 0.53 GB |
| java-owasp-benchmark | 548.4 s / 45.4 s, 1.87 GB | 49.7 s / 22.1 s, 1.36 GB | 46.3 s / 23.1 s, 1.45 GB |

- ts-outline still costs the most memory of any tool: 2.11 GB peak on the cold run and 2.68 GB on the warm runs,
  against 0.46 GB for semgrep. Its cold wall time is within the run-to-run noise noted above (38 to 49 s on
  this machine).
- Call-graph queries, median per query: ts-outline 0.43 s (0.32 GB), the other repos 0.18 to 0.19 s, and the
  corpus 0.16 s. None failed.

## Re-run after the check cache (skim at b36cfd1)

skim was re-measured on 2026-12-12 with the same harness, machine, pinned repos and `--reps 3`, built with
`bun run build` from b36cfd1; only skim was installed in the work dir, so the other tools did not run and their
rows above stand. In [summary.json](../bench/results/summary.json) the top-level skim rows are this run
(`skimRerun`) and `skimRuns` holds 488b450, c319a90 and ac605ca. The compiled binary and `bun src/cli.ts`
reported the same findings on every corpus target.

What changed since ac605ca, all in the check (indexing is unchanged):

- Taint, pattern and secret/IaC scan findings are cached per file in `.skim` (table `check_cache`,
  [src/store/schema.ts](../src/store/schema.ts); [src/rules/cache.ts:18](../src/rules/cache.ts#L18)), keyed by the
  file's content hash, or its Merkle hash where results depend on imported files. A warm check analyses only
  files whose key changed and loads no compiler program when none did.
- Pattern rules carry the words every match needs; a file whose text has none of them for any rule is not parsed
  ([src/rules/pattern.ts:381](../src/rules/pattern.ts#L381), used at
  [src/rules/pattern.ts:608](../src/rules/pattern.ts#L608)).
- Indexing and taint go through TypeScript files one tsconfig program at a time and release each program after
  its files ([src/extract/program.ts:204](../src/extract/program.ts#L204),
  [src/index/indexer.ts:269](../src/index/indexer.ts#L269), [src/rules/taint.ts:115](../src/rules/taint.ts#L115)).
  This helps workspaces with several tsconfigs; ts-outline has one.
- The unused rules read references and edges once as narrow rows instead of full facts per rule
  ([src/store/db.ts:453](../src/store/db.ts#L453)).

Scores: identical to ac605ca. Corpus TP / FP / FN per category, OWASP Benchmark TPR 1.000 and FPR 0.000 on the
four CWEs, the skim finding counts on all six repos (ts-realworld 26, ts-outline 728, py-fastapi-template 103,
go-gin-realworld 38, java-petclinic 8, java-owasp-benchmark 818) and skim's callers on every call-graph sample
both runs drew are the same as in the previous section.

Performance (skim check, cold / warm median, peak RSS cold and warm):

| repo | 488b450 | c319a90 | ac605ca | b36cfd1 |
| --- | --- | --- | --- | --- |
| ts-realworld | 0.8 s / 0.6 s, 0.26 GB | 3.6 s / 0.8 s, 0.45 GB | 1.1 s / 0.8 s, 0.46 / 0.50 GB | 1.1 s / 0.3 s, 0.50 / 0.30 GB |
| ts-outline | 43.1 s / 16.8 s, 2.84 GB | 49.4 s / 18.9 s, 2.59 GB | 47.2 s / 21.9 s, 2.11 / 2.68 GB | 40.2 s / 1.3 s, 2.34 / 0.82 GB |
| py-fastapi-template | 2.5 s / 1.2 s, 0.69 GB | 4.2 s / 1.3 s, 0.66 GB | 2.5 s / 1.1 s, 0.67 / 0.63 GB | 2.9 s / 0.4 s, 0.66 / 0.31 GB |
| go-gin-realworld | 1.6 s / 0.9 s, 0.59 GB | 1.2 s / 0.8 s, 0.57 GB | 1.2 s / 0.8 s, 0.60 / 0.61 GB | 1.4 s / 0.3 s, 0.59 / 0.32 GB |
| java-petclinic | 1.1 s / 0.7 s, 0.52 GB | 1.0 s / 0.6 s, 0.52 GB | 1.1 s / 0.7 s, 0.53 / 0.55 GB | 0.8 s / 0.3 s, 0.51 / 0.30 GB |
| java-owasp-benchmark | 548.4 s / 45.4 s, 1.87 GB | 49.7 s / 22.1 s, 1.36 GB | 46.3 s / 23.1 s, 1.45 / 1.28 GB | 44.0 s / 2.1 s, 1.31 / 0.89 GB |

- Warm checks are 2 to 17 times faster and use half the memory or less: ts-outline 21.9 s to 1.3 s and 2.68 to
  0.82 GB, the OWASP Benchmark 23.1 s to 2.1 s and 1.28 to 0.89 GB.
- Cold checks are not fixed. ts-outline's cold check still takes 40 s and peaks at 2.34 GB, against 2.11 GB at
  ac605ca and 0.46 GB for semgrep. The cold run now also writes the per-file cache. An interleaved run of both
  binaries on the same machine measured 1.89 GB for b3543bb (the parent commit, which has the same cold path)
  against 2.31 GB for ac605ca, so the 0.2 GB rise may be noise, but this run does not show a cold improvement. Nearly all cold time and memory is the TypeScript checker
  on one 2,482-file program (taint and indexing).
- Wall times on this machine vary with background load. This run had a load average of 4 to 5. An earlier
  attempt at a load of about 10 measured ts-outline at 105 s cold and 1.6 s warm, and was discarded.
- Call-graph queries, median per query: ts-outline 0.50 s (0.31 GB), the other repos 0.18 to 0.20 s, and the
  corpus 0.16 to 0.18 s; none failed. Queries do not run the check, so this is the same as ac605ca within noise.

## Re-run after indexed queries, checker trimming and five more deep languages (skim at c61fba4)

skim was re-measured on 2026-12-13 with the same harness, machine, pinned repos (fresh clones at the commits
above) and `--reps 3`, built with `bun run build` from c61fba4. Only skim was installed in the work dir, so the
other tools' rows above stand. In [summary.json](../bench/results/summary.json) the top-level skim rows are this
run (`skimRerun`), and `skimRuns` holds 488b450, c319a90, ac605ca and b36cfd1. The compiled binary and
`bun src/cli.ts` reported the same findings on every corpus target.

What changed since b36cfd1:

- Call-graph queries read each symbol's neighborhood through the edges indexes on first use instead of loading
  every fact, symbol search goes through an FTS5 trigram table, and the binary is compiled with `--bytecode`
  (12a49d9).
- The TypeScript checker does less work per file, and taint skips functions that can reach no sink (e46ae70).
- Swift, Scala, Dart, C and C++ get references, statement slices, flow maps and taint (70f1e6a). None of the six
  repos is in those languages, so this changes no score here.
- A warm-check regression that 12a49d9 introduced was found while running this benchmark, and fixed. The stat
  cache stored each syntax file's same-package files. That list grows with the square of the package size: the
  OWASP Benchmark's single Java package wrote 518 MB of it and made the index 616 MB. A warm check went from 2.1 s
  and 0.89 GB to 3.0 s and 3.1 GB. c61fba4 computes the siblings from the file listing instead
  ([src/lang/syntax.ts](../src/lang/syntax.ts), `PackageLayout`), and the index is now 97 MB.

Scores: corpus TP / FP / FN equal b36cfd1 in every category (F1 1.000). OWASP Benchmark TPR is 1.000 and FPR is
0.000 on the four CWEs. On every call-graph sample that both runs drew, skim reports the same callers. Finding
counts are unchanged on five repos. On ts-outline, taint:open-redirect drops from 5 findings to 1.
[review.json](../bench/results/review.json) sampled 4 of the original 5 and labelled all 4 false positives; 3 of
them are among the dropped findings, and the fourth dropped finding was never sampled. The one left
(server/middlewares/passport.ts:117) is a reviewed false positive: its redirect host comes from
`getValidatedHost`.

Call-graph queries, median per query and peak RSS (codegraph from the first run for reference):

| target | b36cfd1 | c61fba4 | codegraph |
| --- | --- | --- | --- |
| corpus (4 languages) | 0.16 to 0.18 s | 0.06 s, 0.07 GB | 0.12 to 0.19 s, 0.07 GB |
| ts-outline | 0.50 s, 0.31 GB | 0.14 s, 0.11 GB | 0.12 s, 0.07 GB |
| py-fastapi-template | 0.20 s, 0.12 GB | 0.07 s, 0.08 GB | 0.11 s, 0.07 GB |
| go-gin-realworld | 0.18 s, 0.11 GB | 0.06 s, 0.07 GB | 0.13 s, 0.07 GB |
| java-petclinic | 0.18 s, 0.10 GB | 0.07 s, 0.07 GB | 0.12 s, 0.07 GB |

Performance (skim check, cold / warm median, peak RSS cold / warm):

| repo | b36cfd1 | c61fba4 |
| --- | --- | --- |
| ts-realworld | 1.1 s / 0.3 s, 0.50 / 0.30 GB | 0.9 s / 0.2 s, 0.52 / 0.33 GB |
| ts-outline | 40.2 s / 1.3 s, 2.34 / 0.82 GB | 30.9 s / 1.0 s, 2.26 / 0.67 GB |
| py-fastapi-template | 2.9 s / 0.4 s, 0.66 / 0.31 GB | 1.9 s / 0.2 s, 0.63 / 0.34 GB |
| go-gin-realworld | 1.4 s / 0.3 s, 0.59 / 0.32 GB | 1.1 s / 0.2 s, 0.61 / 0.33 GB |
| java-petclinic | 0.8 s / 0.3 s, 0.51 / 0.30 GB | 0.7 s / 0.2 s, 0.52 / 0.31 GB |
| java-owasp-benchmark | 44.0 s / 2.1 s, 1.31 / 0.89 GB | 43.5 s / 1.4 s, 1.36 / 0.82 GB |

- Queries are 2.6 to 3.5 times faster. They now beat codegraph on the corpus and on the three small repos, and are
  within 0.02 s of it on ts-outline.
- The cold ts-outline check is 23% faster (40.2 s to 30.9 s), but its peak RSS barely moved (2.34 to 2.26 GB, against
  0.46 GB for semgrep). Nearly all of that memory is the TypeScript checker on one 2,482-file program.
- The OWASP Benchmark cold check is unchanged; its time goes to Java taint, which none of these commits touched.
- This run had a load average of about 3. Earlier notes on run-to-run noise apply.

## Re-run of index and MCP sessions after the cold-index fix (skim at 759c294 and the working tree on it)

Measured on 2026-12-13 on the same machine and pinned clones. skim was built with `bun run build` from 759c294 and
from the working tree on top of it, which has two step-2 changes:

- The schema gets the index `refs_from` on `refs(from_id)` ([src/store/schema.ts](../src/store/schema.ts)). Since
  5825fe1 the indexer writes each file as it is extracted, with foreign keys deferred to commit. While a deferred
  violation is outstanding, SQLite looks up a parent's child rows on every insert into `symbols`. Without an index on
  `refs.from_id` that lookup scans all of `refs`, so the cost grows with the square of the repo. A CPU profile of a
  cold ts-outline index spent 75% of its 102 s in `upsertSymbol`'s statement. Bisecting the cold index gave
  c61fba4 28.9 s, a98fe2d 23.0 s, e851995 23.9 s, 5825fe1 103.3 s and 759c294 96.8 s. Opening an index whose
  SQLite indexes or triggers differ from the build's DDL now fails with the usual "delete .skim" error
  ([src/store/db.ts](../src/store/db.ts), `initSchema`).
- Symbol signatures are printed in full and then cut at 300 characters with a hash of the whole text
  ([src/extract/symbols.ts](../src/extract/symbols.ts)). 5825fe1 dropped `NoTruncation`, and the checker's
  "... n more ..." depends on what it has already resolved. An edit, rename and delete of `app/utils/history.ts`
  then left one ts-outline signature different from a fresh index of the same tree. EXTRACTOR_VERSION is 15.

Harness: `bun run bench:mcp <work-dir> --bin <skim> --label <name>` ([bench/mcp.ts](../bench/mcp.ts)) works on scratch
copies, made without any `.skim` the clones hold. For each repo it runs:

- the CLI index 3 times cold (no `.skim`) and 3 times warm;
- an MCP server whose first call builds the index;
- a new server over that index;
- one persistent server that asks 6 questions 5 times each, interleaved, at budget 2048. The questions are the repo
  overview, one file, one symbol, a name search, `skim_context` and `skim_trace` callers at depth 2.

Each answer is checked to be no error, within its token budget, of the expected `data.kind`, and identical across the
repetitions. The same persistent server then answers after an edit, a rename and a delete of the sampled file. Its
fact tables are compared row by row with a fresh index of a copy given the same changes. The sampled symbols are
picked once into `targets.json`, so both builds answer the same questions. Wall times include the stdio round trip.
Peak RSS comes from `/usr/bin/time -l`, and the RSS during queries was sampled after each call. Full results are in
`skimSession` in [summary.json](../bench/results/summary.json).

Index, median of 3 and the highest peak RSS:

| repo | cold index, 759c294 | cold index, this tree | warm index, 759c294 | warm index, this tree |
| --- | --- | --- | --- | --- |
| ts-realworld | 857 ms, 0.33 GB | 599 ms, 0.32 GB | 77 ms, 0.07 GB | 71 ms, 0.07 GB |
| ts-outline | 132.9 s, 1.84 GB | 19.8 s, 2.07 GB | 313 ms, 0.11 GB | 165 ms, 0.11 GB |
| py-fastapi-template | 1.54 s, 0.56 GB | 1.96 s, 0.53 GB | 77 ms, 0.07 GB | 90 ms, 0.07 GB |
| go-gin-realworld | 335 ms, 0.30 GB | 335 ms, 0.30 GB | 62 ms, 0.07 GB | 61 ms, 0.07 GB |
| java-petclinic | 310 ms, 0.26 GB | 273 ms, 0.26 GB | 67 ms, 0.07 GB | 63 ms, 0.07 GB |
| java-owasp-benchmark | 10.3 s, 1.38 GB | 12.5 s, 1.21 GB | 766 ms, 0.42 GB | 773 ms, 0.42 GB |

MCP session, median / p90 of 5 calls in ms, and the incremental answers in the same session:

| repo | build | repo | file | symbol | search | context | trace | edit / rename / delete | peak RSS (queries / with edits) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| ts-realworld | 759c294 | 111 / 138 | 61 / 62 | 26 / 371 | 29 / 58 | 36 / 56 | 35 / 61 | 529 ms / 293 ms / 93 ms | 0.50 / 0.64 GB |
|  | this tree | 67 / 91 | 41 / 52 | 22 / 360 | 23 / 27 | 22 / 23 | 22 / 23 | 326 ms / 248 ms / 76 ms | 0.47 / 0.61 GB |
| ts-outline | 759c294 | 562 / 582 | 131 / 132 | 96 / 1714 | 93 / 137 | 91 / 94 | 88 / 94 | 462.5 s / 486.8 s / 1.67 s | 1.44 / 2.41 GB |
|  | this tree | 468 / 621 | 125 / 288 | 86 / 1972 | 90 / 118 | 83 / 141 | 88 / 106 | 26.6 s / 22.6 s / 1.58 s | 1.33 / 2.74 GB |
| py-fastapi-template | 759c294 | 80 / 95 | 43 / 56 | 24 / 63 | 66 / 92 | 25 / 26 | 24 / 24 | 190 ms / 312 ms / 196 ms | 0.38 / 0.48 GB |
|  | this tree | 80 / 93 | 43 / 50 | 24 / 60 | 67 / 89 | 26 / 27 | 25 / 25 | 166 ms / 217 ms / 167 ms | 0.38 / 0.49 GB |
| go-gin-realworld | 759c294 | 65 / 73 | 38 / 41 | 20 / 65 | 57 / 68 | 20 / 22 | 19 / 20 | 297 ms / 277 ms / 279 ms | 0.35 / 0.52 GB |
|  | this tree | 65 / 72 | 37 / 42 | 19 / 66 | 56 / 65 | 20 / 21 | 19 / 20 | 263 ms / 250 ms / 235 ms | 0.34 / 0.49 GB |
| java-petclinic | 759c294 | 79 / 260 | 42 / 50 | 24 / 56 | 24 / 25 | 23 / 31 | 23 / 60 | 241 ms / 333 ms / 229 ms | 0.30 / 0.38 GB |
|  | this tree | 69 / 77 | 38 / 40 | 20 / 55 | 21 / 22 | 20 / 22 | 20 / 26 | 219 ms / 294 ms / 206 ms | 0.30 / 0.52 GB |
| java-owasp-benchmark | 759c294 | 1036 / 1506 | 850 / 1077 | 777 / 816 | 1018 / 1363 | 722 / 865 | 774 / 1011 | 49.0 s / 50.1 s / 42.5 s | 0.92 / 0.94 GB |
|  | this tree | 924 / 1128 | 779 / 931 | 709 / 1030 | 942 / 1073 | 721 / 782 | 726 / 1104 | 11.1 s / 10.0 s / 10.5 s | 0.80 / 0.93 GB |

Correctness: every answer of both builds was valid and stable. The incremental facts equal a fresh index on all six
repos for this tree. For 759c294 they differ on ts-outline, in one signature, which is the second fix above.

Against the targets for ts-outline (cold under 20 s and 1.5 GB, warm under 0.5 s and 400 MB, queries under 100 ms):

- Cold index: met in time, missed in memory. The runs were 22.5, 19.8 and 18.7 s at 2.07 GB peak. An earlier
  attempt at a load average of 8 to 12 measured 22.1 to 27.3 s. Nearly all of the memory is the TypeScript checker
  on the one 2,482-file program.
- Warm index: met, at 165 ms and 0.11 GB. A warm MCP server peaks at 1.33 GB, above the target, because a session
  keeps the call graph and source caches.
- Queries: missed for the overview and the file. The overview takes 468 ms; most of it is reading every edge and
  reference for the repo map (`listEdges`, `listRefs`), plus `git` and the workspace scan of the refresh. The
  file takes 125 ms. Symbol (86 ms), search (90 ms), context (83 ms) and trace (88 ms) are under 100 ms at the
  median. The first symbol answer of each server takes 1.5 to 2.0 s, at both builds; this was not profiled, and
  loading the statement grammars on first use is the likely cause.
- An edit of `app/utils/history.ts` re-extracts 1,752 files: their Merkle hashes include every file they import,
  transitively. It took 26.6 s in the session, against 462 s at 759c294.

The OWASP Benchmark's incremental answers fell from 42 to 50 s to 10 to 11 s, also because of the `refs_from` index.
Its warm questions take 0.7 to 0.9 s, most of it in refreshing a 5,727-file workspace: file listing, Merkle hashes
and strongly connected components. That is no better than at 759c294.

`bun run bench --reps 3` with only skim installed gives the same corpus rows (F1 1.000), OWASP TPR 1.000 and FPR
0.000, and the same skim callers on every call-graph sample as c61fba4. Finding counts differ from c61fba4 on
ts-realworld, ts-outline and the OWASP Benchmark. A `skim check` of 759c294 and of this tree report the same unused
findings on those three repos, so the change comes from commits between c61fba4 and 759c294, not from this step.
The agreement rows that involve skim still use the earlier counts.

The cold `check` timings vary with load. In one run, ts-outline took 42.1 s cold and 1.0 s warm. Interleaved
ts-outline cold checks, three each, gave 759c294 158 / 113 / 115 s, this tree 38.0 / 41.7 / 37.0 s, and c61fba4
42.3 / 35.1 / 40.5 s, at load averages of 4 to 10. The cold check therefore matches c61fba4 again, and 759c294 is
about three times slower: `check` indexes first. Peak RSS was 2.0 to 2.2 GB for this tree.

## Native Rust build (skim 0.1.0, Rust, after the cutover)

Measured on 2026-12-16 on the same machine (Apple M2) and the same pinned clones, with the release binary of commit
43e8a84 built by `cargo build --release --locked`. Since the first Rust measurement (3beb4a0) the build gained: group
nodes for package siblings in the Merkle graph (linear instead of quadratic edges), a per-run file-discovery cache,
shared memoized reads of the fact tables, parallel read-only connections for the `unused` and package rules, ordered
parallel file reads, and an extraction key built from the interfaces of the imported files (below). The Bun
implementation and its compiled binary were removed in the cutover; the Bun numbers below are the retained ones from
the sections above (HEAD's earlier [summary.json](../bench/results/summary.json)), not a fresh run. The competitor
tools were not installed in this work dir, so their numbers also stand as measured earlier. Rust raw results are in
[rust-final.json](../bench/results/rust-final.json) (`bench/run.ts --reps 3`, plus the MCP run under `mcp`:
`bench/mcp.ts --label rust-final --reps 5 --index-reps 3`), run in a scratch work dir that was deleted afterwards.
The machine was shared: the load average was 8 to 26 during these runs (13.7 and 8.1 at the start of the one recorded
here, 4.3 during the MCP run). The check benchmark was run six times in a row and the spread between runs is large
(below), so every time is noisy and the two largest repos are the least reliable; no run was repeated on an idle
machine.

Correctness:

- Corpus, against the expected findings: taint 16/0/0, architecture 4/0/0, unused 5/0/0, idempotency 10/0/0 and
  call graph 56/0/0 (tp/fp/fn); precision and recall 1.000 in each, in all six runs.
- OWASP Benchmark (2,740 cases): TPR 1.000 and FPR 0.000 for sqli, cmdi, xss and pathtraver, in all six runs.
- Through MCP, every answer on all six repos was valid and stable, and the facts after an edit, a rename and a delete
  equal a fresh index (`parity.equal` true on all six).
- Outside the harness, the facts tables and Merkle hashes of an incremental index equal those of a fresh index of the
  same tree on all six repos after a no-op, a body edit and an added export of the most imported file, and after
  deleting it (the checks compared the `files`, `symbols`, `edges`, `refs`, `effects`, `entry_points`, `services`,
  `routes`, `components` and `projects` tables and the Merkle hashes).
- `skim check --root .` on this repository exits 0 with no findings.

Narrowed re-extraction: a file's Merkle hash still covers the content of everything it imports (the check caches key on
it), but its facts are re-extracted only when its own content or the *interface* of something it imports changes. For
TypeScript the interface is the exported names, signatures, declared and inferred types, decorators and constant
initializers of a file, with function bodies left out; the other languages show all of a file's content to its
importers, so a body edit there still re-extracts the importers. A body edit of `app/utils/history.ts` in ts-outline,
imported by about 1,750 of the 2,484 files, re-extracts 1 file and takes 0.65 s (it re-extracted 1,752 files and took
13.2 s before); adding an export to the same file still re-extracts 1,752 files and takes 12.6 s, because its interface
changed. A body edit of the most imported file of each repo re-extracted 1 file in ts-realworld and in ts-outline
(`app/hooks/useStores.ts`, 251 importers), 1 in py-fastapi-template, and 21 in go-gin-realworld, 41 in java-petclinic
and 17 in java-owasp-benchmark. The one known gap in the TypeScript key: a type that prints the same from two different
declarations is not told apart.

`skim check`, cold / warm median, Rust against the earlier Bun build (compiled binary). The Rust columns are the
recorded run; the range is over the six runs:

| repo | Bun cold | Rust cold | Bun warm | Rust warm (range) | Rust peak RSS (cold) |
| --- | --- | --- | --- | --- | --- |
| ts-realworld | not retained here | 355 ms | not retained here | 68 ms (65-175 ms) | 78 MB |
| ts-outline | 30.9 s, 2.26 GB | 21.7 s | 1012 ms | 490 ms (490-1045 ms) | 1.12 GB |
| py-fastapi-template | not retained here | 1.0 s | not retained here | 135 ms (90-137 ms) | 97 MB |
| go-gin-realworld | not retained here | 395 ms | not retained here | 69 ms (66-100 ms) | 63 MB |
| java-petclinic | not retained here | 405 ms | not retained here | 132 ms (69-162 ms) | 53 MB |
| java-owasp-benchmark | 43.5 s, 1.36 GB | 19.0 s | 1433 ms | 700 ms (534-1707 ms) | 870 MB |

Before this step the same machine, at a load of 5 to 11, measured the warm `check` of ts-outline at 0.92 to 0.96 s
and of java-owasp-benchmark at 1.41 to 1.57 s (best of 12). After it, best of 12 at a load of 11 to 14 was 507 ms and
537 ms (CPU time about 0.72 s). The warm path is a refresh (about 170 to 200 ms on ts-outline: file discovery about 50
ms, frontend setup about 45 ms, Merkle hashes about 35 ms) followed by the rules; the `unused` rules are the longest
(about 330 ms on ts-outline before moving the largest read, 305,000 use rows, to its own connection). The cold times
here are higher than at 3beb4a0 because the machine was more loaded, not because the build is slower: cold indexing
alone was 8.2 s (ts-outline) and 6.4 s (java-owasp-benchmark) in the MCP run at a load of 4.

Index and MCP sessions of the Rust build (median of 3 index runs; median of 5 calls on one persistent server):

| repo | cold index | warm index | repo call | file | symbol | search | context | trace | edit / rename / delete | peak RSS |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| ts-realworld | 114 ms | 38 ms | 60 ms | 27 ms | 37 ms | 37 ms | 38 ms | 37 ms | 61 / 64 / 62 ms | 84 MB |
| ts-outline | 8.2 s | 161 ms | 464 ms | 136 ms | 152 ms | 146 ms | 147 ms | 147 ms | 446 ms / 7.8 s / 810 ms | 1.33 GB |
| py-fastapi-template | 780 ms | 50 ms | 89 ms | 37 ms | 52 ms | 97 ms | 50 ms | 53 ms | 93 / 117 / 144 ms | 41 MB |
| go-gin-realworld | 233 ms | 40 ms | 70 ms | 31 ms | 41 ms | 62 ms | 41 ms | 43 ms | 161 / 171 / 196 ms | 39 MB |
| java-petclinic | 181 ms | 49 ms | 85 ms | 35 ms | 50 ms | 50 ms | 48 ms | 49 ms | 224 / 408 / 204 ms | 32 MB |
| java-owasp-benchmark | 6.4 s | 270 ms | 389 ms | 229 ms | 245 ms | 396 ms | 242 ms | 242 ms | 6.7 s / 6.6 s / 7.1 s | 1.11 GB |

The ts-outline MCP edit fell from 8.1 s to 446 ms with the narrowed re-extraction. Its rename still takes 7.8 s: a
rename removes a file and adds another, and the new file's exports are an interface change for everything that can
see it. Edits of java-owasp-benchmark still cost about 6.7 s, because Java importers see the whole content of an
edited file.

Against the Bun build (this tree): cold index is faster on the two largest repos, the cold `skim check` of those two is
about half the Bun time or better when the machine is not loaded, peak memory is several times lower on a cold check,
and the small repos are about equal. Where the Rust build is not better, or the goal was not met:

- The goal of a warm `skim check` under 500 ms on ts-outline and java-owasp-benchmark was not met robustly. The
  recorded run gave 490 ms and 700 ms; across six runs at load 8 to 26 the medians were 490 to 1045 ms (ts-outline)
  and 534 to 1707 ms (java-owasp-benchmark), and the best of 12 on a quieter moment was 507 ms and 537 ms. Only one
  run of ts-outline was under 500 ms.
- Edits of Java, Go and Python files still re-extract their importers (Go 21, Java 41 and 17 files in the checks above).
- A rename of a widely imported TypeScript file costs a full re-extraction of what imports it.
- Peak memory of the persistent server on ts-outline is 1.33 GB, more than the cold `check` (1.12 GB); the reason
  was not investigated.
- The explore-repo question on ts-outline takes about 464 ms.
- Run-to-run noise at a load of 8 to 26 is large; none of these comparisons was repeated on an idle machine.

Competitors: unchanged from the sections above. Those runs compared the Bun build with semgrep, dependency-cruiser,
knip, codegraph and srcwalk, and were not repeated for the Rust build, so no new Rust-against-competitor claim is made
here.

Limitations of this build, in addition to the earlier ones:

- Rust macros are not expanded, so calls made only through macros stay unresolved.
- Java `@Qualifier` is not honoured: with several implementations of an injected interface, all of them are shown as
  dispatch candidates.
- `compile_commands.json` is read as text and never run. Flags decide only `#if`/`#ifdef`/`#elif` conditions made of
  `-D`/`-U` macros; a macro defined in a header is undecided and both branches are kept. Entries that disagree for
  one file, response files (`@file`) and malformed files leave resolution as without a database, with a caveat.
- Three reference-comparison tests read the repository's own `node_modules` (`@types/node`, `bun-types`); a fresh
  clone needs `bun install` in `bench/` and a `node_modules` link to it before they pass.

## Reproducing

The harness is Bun tooling in `bench/` (run `bun install` there once); the product needs none of it.

```sh
cargo build --release --locked
cd bench
bun run bench <work-dir> --bin ../target/release/skim --reps 3   # work-dir holds tools/ and repos/ as described in run.ts
bun run bench:sample <work-dir> 15       # review candidates
bun run bench:mcp <work-dir> --bin ../target/release/skim --label <name> --reps 5 --index-reps 3   # index and MCP sessions
```
