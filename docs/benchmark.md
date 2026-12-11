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
- skim was built from the commit under test; skim's `src/` and rules were not changed for the benchmark.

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

- Java security on the OWASP Benchmark: semgrep has 6 to 9 times skim's recall; skim has no Java XSS rules and
  misses common Java sinks.
- Repos whose root tsconfig only references other projects: skim analyses nothing and reports wrong unused
  dependencies.
- Unused class and enum members in packages whose `main` points at source.
- Call-graph recall against codegraph on Java tests, JSX through HOC wrappers, inherited members and overloads.
- Speed and memory on large repos: cold check is 9 minutes on the OWASP Benchmark, and peak RSS is the highest of
  all tools on every repo.

## Reproducing

```sh
bun run bench <work-dir> --reps 3        # work-dir holds tools/ and repos/ as described in bench/run.ts
bun run bench:sample <work-dir> 15       # review candidates
```
