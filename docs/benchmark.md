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

## Reproducing

```sh
bun run bench <work-dir> --reps 3        # work-dir holds tools/ and repos/ as described in bench/run.ts
bun run bench:sample <work-dir> 15       # review candidates
```
