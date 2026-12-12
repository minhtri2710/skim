# skim defects found by the benchmark

Found while running `bun run bench` against skim 0.1.0 at commit 488b450. The benchmark measured skim as it
was; the entries below keep the original description and repro. Each entry has a minimal repro; `skim` is the
compiled binary and every command runs from the repro directory.

## Status

| # | defect | status |
| --- | --- | --- |
| 1 | solution tsconfig indexes no files | fixed in 683eff0: project references are followed transitively (ts-realworld: 36 files indexed) |
| 2 | interface members are not symbols | fixed in 683eff0: interface method and property signatures and abstract methods are symbols |
| 3 | argument-vector spawns flagged | fixed in c88bfcd and c319a90: flagged only when the program is tainted, or a shell runs a tainted `-c`/`/c` command |
| 4 | members hidden by `main` | fixed in 683eff0: a `"private": true` package has no public entries |
| 5 | idempotency without `@types/express` | fixed in 2d324b3: calls on values from untyped package imports (`express()`, `new Pool()`) are attributed to the package by syntax; the corpus case is found without `node_modules` (re-run at ac605ca) |
| 6 | OWASP Benchmark misses and FPs | fixed in c88bfcd: cases A, B, D, H are reported and G is not; Java XSS sinks added (see docs/benchmark.md for the re-run) |
| 7 | type-only cycles not reported | documented in 683eff0: `no-circular` includes type-only imports (README); the ts-realworld miss came from #1 |
| 8 | same-package types across source roots | fixed in 683eff0: a test source set also sees `src/main/<lang>/<pkg>` |
| 9 | call-graph misses | fixed in 683eff0: `export default hoc(X)` renders, overloads (`findAll(Pageable)`), and getter reads as calls (`BaseTask.options`) |

## 1. TypeScript solution tsconfig (project references) indexes no files

ts-realworld's root `tsconfig.json` is a solution config: `"files": []`, `"include": []` and `references` to
`tsconfig.app.json` / `tsconfig.spec.json`, the layout Nx and `tsc --init` for composite projects produce. skim does
not follow the references, so all 64 files are "other (unindexed)". Every skim result on that repo is empty or
wrong: no call graph (0 of 20 sampled functions comparable), every runtime dependency reported unused.

```sh
mkdir -p src
echo '{ "files": [], "include": [], "references": [{ "path": "./tsconfig.app.json" }] }' > tsconfig.json
echo '{ "compilerOptions": { "module": "commonjs" }, "include": ["src/**/*.ts"] }' > tsconfig.app.json
printf 'export function a(): number { return 1; }\n' > src/a.ts
printf 'import { a } from "./a";\nconsole.log(a());\n' > src/main.ts
skim index && skim overview      # "other: 4 files (unindexed)"; no typescript files
```

Expected: the files of each referenced project are indexed (moving `tsconfig.app.json` to `tsconfig.json` indexes
both files).

## 2. Interface members are not symbols

`skim query callers src/notifier.ts:Notifier.send` on the call-graph corpus (`bench/corpus/callgraph/ts`) fails with
"no symbol"; `skim outline src/notifier.ts` lists the `Notifier` interface without its members. Callers of an
interface method (dispatch through the interface type) cannot be asked for. Implementations' methods are indexed.

## 3. Argument-vector process spawns flagged as command injection (Go, Java)

`exec.Command("ping", "-c", "1", host)` (Go) and `new ProcessBuilder("ping", "-c", "1", host)` (Java) are reported as
command-injection. No shell parses the arguments, so `host` cannot inject a command (at most an option, which
these corpus cases do not test). The catalog sinks for these calls have `args: null` (every argument is a sink) and
no check that the program is a shell. Repro: `bench/corpus/taint/go/main.go:43` and
`bench/corpus/taint/java/src/main/java/com/example/corpus/UserController.java:54` (both `shouldFlag: false` in
`bench/corpus/expected.json`).

## 4. Unused class and enum members hidden when package.json `main` points at source

In `bench/corpus/unused/ts`, `Calculator.reset` and `Color.Blue` are never used but not reported. The package's
`main` is `src/index.ts`, which imports both types, and skim exempts public members of classes and enums reachable
from a package entry. Deleting `main` from package.json makes both findings appear. The exemption is right for a
published library, but `"private": true` marks this package as not published.

## 5. Idempotency rule silent without installed type declarations

`bench/corpus/idempotency/ts/src/server.ts:10` (an Express webhook handler inserting without a dedupe guard) is not
reported when `node_modules` is absent: skim does not recognise the Express routes as entry points without
`@types/express`. Copying a stub `node_modules/@types/express` into the fixture makes the finding appear. The other
analyzers were also run without installing dependencies; this is recorded as a limitation, not only a defect.

## 6. OWASP Benchmark Java misses and false positives

Repros: one file each under `src/main/java/r/`, each with a `request.getParameter` source.

| case | code | result |
| --- | --- | --- |
| A | `c.prepareCall("{call " + param + "}")` | missed: `prepareCall` is not a SQL sink |
| B | `new java.io.FileInputStream(new java.io.File("/tmp/" + param))` | missed: the fully qualified constructor is not matched |
| C | `new File("/tmp/" + param)` | reported (control for B) |
| D | `args.add("echo " + param); pb.command(args); pb.start();` | missed: taint through a `List` into `ProcessBuilder.command` |
| H | `Runtime.getRuntime().exec("echo " + param)` | missed: single-string `exec` |
| G | `String bar = (7 * 18) + num > 200 ? "constant" : param;` with `num = 106` | reported: the constant condition always picks `"constant"` (false positive) |

skim has no Java XSS sinks (`response.getWriter().print*`), so its XSS score on the benchmark is 0 by construction.
These cases account for most of skim's low OWASP true-positive rate (sqli 0.143, cmdi 0.056, pathtraver 0).

## 7. Type-only import cycles not reported

ts-realworld's `article.model.ts` and `comment.model.ts` import each other's interfaces. dependency-cruiser and knip
report the cycle; skim drops type-only imports from the cycle graph. Whether a type-only cycle is a problem is a
policy choice; skim's `no-circular` documentation does not say it ignores them.

## 8. Java same-package types not resolved across source roots

Maven and Gradle put tests in `src/test/java/<pkg>` beside `src/main/java/<pkg>`; a test in the same package uses the
main classes without an import. skim resolves an unimported type only within the file's own source root, so calls
like `pet.setName(...)` or `petValidator.validate(...)` in petclinic's `owner/*Tests.java` have no callee. This is
most of the gap between skim and codegraph on java-petclinic (for example `NamedEntity.setName`: skim 5 calling
functions, codegraph 16).

```sh
mkdir -p src/main/java/p src/test/java/p
printf 'package p;\npublic class Pet { public void setName(String n) {} }\n' > src/main/java/p/Pet.java
printf 'package p;\nclass PetTests { void t() { Pet pet = new Pet(); pet.setName("x"); } }\n' > src/test/java/p/PetTests.java
skim index && skim query callers src/main/java/p/Pet.java:Pet.setName   # no callers
```

Expected: `PetTests.t` as a caller. Adding `import p.Pet;` to the test, or moving it to `src/main/java/p`, makes it
appear.

## 9. Call-graph misses observed on real repos (no minimal repro yet)

- ts-outline `app/scenes/DocumentPublish.tsx:DocumentPublish`: the component is exported as
  `export default observer(DocumentPublish)` and rendered as `<DocumentPublish/>` in
  `app/scenes/Document/components/Document.tsx:294` and `app/actions/definitions/documents.tsx:566`. skim reports
  neither render; codegraph reports both.
- java-petclinic `VetRepository.findAll(Pageable)` (overload at `vet/VetRepository.java:56`): skim reports no callers,
  but `vet/VetController.java:69` calls `vetRepository.findAll(pageable)`.
- Inherited dispatch: `this.options` / `this.perform` in a base class (`server/queues/tasks/base/BaseTask.ts`) is not
  a caller of the subclass override in skim; codegraph reports it.
