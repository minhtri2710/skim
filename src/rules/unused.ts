import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import ts from "typescript";
import { LIFECYCLE_MEMBERS } from "../lang/catalog.ts";
import { isTypeScriptFamily, type Language } from "../lang/registry.ts";
import { DYNAMIC_MEMBER_ACCESS, findingId, MODULE_NAME, type EntryPointFact, type FileFact, type FindingFact, type SymbolFact } from "../model.ts";
import { readText, workspaceFiles } from "../nav/files.ts";
import { displayTarget } from "../slice/target.ts";
import type { Store, Use } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import type { RulesConfig } from "./config.ts";
import { CONFIG_FILE, configFacts, type ConfigFacts } from "./config-ast.ts";
import { importEdges } from "./imports.ts";

/**
 * knip-style dead code rules. unused:file: a TS/JS or Python file that no entry file reaches through imports.
 * unused:export: a top-level TS/JS export that no other file references (calls, reads, types, imports and
 * re-exports all count, from the checker's reference facts); an exported Go function or type nothing outside its
 * package uses; a public top-level Python function or class nothing outside its file uses (see syntaxExports).
 * unused:dependency: a package.json dependency that no file imports (code, CSS @import, the tsconfig JSX runtime),
 * no script runs, and no tool config of its package names (config-ast.ts: imports, requires, plugin and preset names,
 * read from the config's syntax). Entry files: package.json main/module/exports/bin and the files its scripts run,
 * pyproject scripts, Python scripts with a __main__ guard, files with entry points (routes, consumers, ...), test
 * files, conventional names (DEFAULT_ENTRIES: index, main, cli, server, app, tool configs, framework pages, layouts
 * and routes, Storybook stories, migrations and seeds), the setup, preset and entry files tool configs name, and the
 * entries regexes of .skim-rules.yaml.
 */

const DEFAULT_ENTRIES = new RegExp(
  [
    "(^|/)(index|main|cli|server|app)\\.[cm]?[jt]sx?$",
    "\\.d\\.[cm]?ts$",
    // tool configs: vite, vitest, jest, playwright, tailwind, postcss, eslint, babel, next, nuxt; their setup files and rc scripts
    "(^|/)[^/]+\\.(config|setup)\\.[cm]?[jt]s$",
    "(^|/)\\.(eslintrc|babelrc|prettierrc|stylelintrc|lintstagedrc|mocharc)\\.[cm]?js$",
    // Next.js app router files, pages router pages, middleware and instrumentation
    "(^|/)app/(.+/)?(page|layout|template|route|loading|error|global-error|not-found|default|head|icon|apple-icon|opengraph-image|twitter-image|sitemap|robots|manifest)\\.[cm]?[jt]sx?$",
    "(^|/)pages/.+\\.[cm]?[jt]sx?$",
    "(^|/)(src/)?(middleware|instrumentation)\\.[cm]?[jt]s$",
    // Storybook stories and its config directory
    "\\.stories\\.[cm]?[jt]sx?$",
    "(^|/)\\.storybook/[^/]+\\.[cm]?[jt]sx?$",
    // migrations and seeds: Prisma, Sequelize, Knex, TypeORM, Django, Alembic
    "(^|/)prisma/seed\\.[cm]?[jt]s$",
    "(^|/)(migrations|seeders|seeds)/.+\\.([cm]?[jt]s|py)$",
    "(^|/)(__main__|__init__|main|app|cli|server|manage|wsgi|asgi|setup|conftest)\\.py$",
    "(^|/)alembic/(env|versions/[^/]+)\\.py$",
  ].join("|"),
);
const DECLARATION = /\.d\.[cm]?ts$/;
const MAIN_GUARD = /^if\s+__name__\s*==\s*["']__main__["']\s*:/m;
const STYLESHEET = /\.(css|scss|sass|less|pcss)$/;
const STYLE_IMPORT = /@(?:import|plugin|use|forward)\s+(?:url\(\s*)?["']([^"'./][^"']*)["']/g;
const JSX_RUNTIME = new Set([ts.JsxEmit.ReactJSX, ts.JsxEmit.ReactJSXDev]);
const EXPORT_KINDS = new Set<SymbolFact["kind"]>(["function", "arrow", "class", "interface", "type", "enum", "variable"]);
const DEPENDENCY_FIELDS = ["dependencies", "devDependencies", "optionalDependencies"] as const;
const UNUSED_CAVEAT = "static imports and references only: files loaded by computed paths, reflection or framework conventions skim does not know are not seen";
/** Go names the toolchain calls by convention. */
const GO_RESERVED = /^(main|init)$|^(Test|Benchmark|Example|Fuzz)([A-Z_]|$)/;
const GO_GENERATED = /^\/\/ Code generated .* DO NOT EDIT\.$/m;
const GO_PACKAGE = /^package\s+(\w+)/m;
/** Files outside Python code that may name a Python function: configs, process and container files. */
const PY_CONFIG = /\.(toml|cfg|ini|ya?ml)$|(^|\/)(Procfile|Dockerfile)$/;
const PY_ALL = /^__all__\s*(?::[^=]+)?=\s*[[(]([^\])]*)[\])]/m;
const SYNTAX_EXPORT_KINDS = new Set<SymbolFact["kind"]>(["function", "class"]);
const SYNTAX_EXPORT_CAVEAT = "references the scope resolver binds, and no mention of the name in another package's (Go) or file's (Python) code: uses by reflection or computed names are not seen";

type Json = Record<string, unknown>;

function readJson(path: string): Json | null {
  if (!existsSync(path)) return null;
  try {
    const v: unknown = JSON.parse(readFileSync(path, "utf8"));
    return v !== null && typeof v === "object" && !Array.isArray(v) ? (v as Json) : null;
  } catch {
    return null;
  }
}

/** compilerOptions of a tsconfig.json, which may hold comments and trailing commas. */
function tsconfigOptions(path: string): Json {
  if (!existsSync(path)) return {};
  const options: unknown = ts.readConfigFile(path, ts.sys.readFile).config?.compilerOptions;
  return options !== null && typeof options === "object" ? (options as Json) : {};
}

/** Package name of a bare import specifier: "@scope/name/sub" -> "@scope/name", "name/sub" -> "name". */
function packageName(spec: string): string {
  return spec.split("/").slice(0, spec.startsWith("@") ? 2 : 1).join("/");
}

function strings(v: unknown): string[] {
  if (typeof v === "string") return [v];
  if (v !== null && typeof v === "object") return Object.values(v).flatMap(strings);
  return [];
}

function keysOf(json: Json, field: string): string[] {
  const v = json[field];
  return v !== null && typeof v === "object" ? Object.keys(v) : [];
}

interface Manifest {
  /** Logical path of the package.json and its directory prefix ("" or "dir/"). */
  path: string;
  dir: string;
  json: Json;
  text: string;
}

function manifests(ws: Workspace, files: readonly string[]): Manifest[] {
  return files
    .filter((f) => f === "package.json" || f.endsWith("/package.json"))
    .flatMap((path) => {
      const text = readText(ws, path);
      let json: unknown;
      try {
        json = text === null ? null : JSON.parse(text);
      } catch {
        return [];
      }
      if (json === null || typeof json !== "object" || Array.isArray(json)) return [];
      return [{ path, dir: path.slice(0, -"package.json".length), json: json as Json, text: text! }];
    });
}

/** A path named by a manifest, as an existing workspace file: as written, or its source under src/ for a build output. */
function sourceOf(dir: string, rel: string, known: ReadonlySet<string>): string | null {
  const clean = rel.replace(/^\.\//, "");
  const direct = dir + clean;
  if (known.has(direct)) return direct;
  const stem = clean.replace(/^(dist|build|lib|out)\//, "src/").replace(/\.(d\.)?[cm]?[jt]sx?$/, "");
  for (const ext of [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"]) if (known.has(dir + stem + ext)) return dir + stem + ext;
  for (const ext of ["/index.ts", "/index.js"]) if (known.has(dir + clean.replace(/\/$/, "") + ext)) return dir + clean.replace(/\/$/, "") + ext;
  return null;
}

/** Words of package.json scripts, split at whitespace and shell operators. */
function scriptWords(json: Json): string[] {
  return strings(json.scripts).flatMap((s) => s.split(/[\s;&|()<>="'`]+/)).filter((w) => w !== "");
}

function manifestEntries(m: Manifest, known: ReadonlySet<string>): string[] {
  const named = [...strings(m.json.main), ...strings(m.json.module), ...strings(m.json.exports), ...strings(m.json.bin), ...strings(m.json.browser)];
  return [...named, ...scriptWords(m.json)].map((p) => sourceOf(m.dir, p, known)).filter((p): p is string => p !== null);
}

/** Files named by "pkg.module:function" console scripts in pyproject.toml files. */
function pyprojectEntries(ws: Workspace, files: readonly string[], known: ReadonlySet<string>): string[] {
  const out: string[] = [];
  for (const path of files.filter((f) => f === "pyproject.toml" || f.endsWith("/pyproject.toml"))) {
    const dir = path.slice(0, -"pyproject.toml".length);
    for (const m of (readText(ws, path) ?? "").matchAll(/=\s*["']([A-Za-z_][\w.]*):[\w.]+["']/g)) {
      const mod = m[1]!.replace(/\./g, "/");
      const hit = [`${dir}${mod}.py`, `${dir}${mod}/__init__.py`, `${dir}src/${mod}.py`, `${dir}src/${mod}/__init__.py`].find((f) => known.has(f));
      if (hit) out.push(hit);
    }
  }
  return out;
}

/** 1-based line of the first occurrence of a quoted key in a text; 1 when absent. */
function lineOfKey(text: string, key: string): number {
  const at = text.indexOf(JSON.stringify(key));
  return at < 0 ? 1 : text.slice(0, at).split("\n").length;
}

/** Languages whose class members the unused-member rule checks: TS/JS through the checker, the rest through scope-resolved refs. */
const MEMBER_LANGUAGES = new Set<Language>(["typescript", "javascript", "python", "java", "csharp", "kotlin"]);
/** Languages that see each other's members (Kotlin calls Java and back), for the textual guard. */
const JVM = new Set<Language>(["java", "kotlin"]);
const MEMBER_KINDS = new Set<SymbolFact["kind"]>(["method", "arrow", "field"]);
const DUNDER = /^__\w+__$/;
const WORD = /[A-Za-z_$][\w$]*/g;
const MEMBER_CAVEAT = "references the checker or the scope resolver binds: members reached by reflection, templates or serialization are not seen";

/** "a/b.ts#Foo.bar" -> "a/b.ts#Foo"; null for a top-level symbol. */
function parentId(s: SymbolFact): string | null {
  const qualified = s.id.slice(s.file.length + 1);
  const dot = qualified.lastIndexOf(".");
  return dot < 0 ? null : `${s.file}#${qualified.slice(0, dot)}`;
}

/** Classes and enums whose members some code reads by a computed name (this[key], getattr(self, name), Object.values(E)), sorted. */
export function dynamicMemberTargets(store: Store): string[] {
  return store.refTargets(DYNAMIC_MEMBER_ACCESS).sort();
}

/** The index tables the unused rules read, each read once per run. */
interface Facts {
  files: readonly FileFact[];
  languages: ReadonlyMap<string, Language>;
  symbols: readonly SymbolFact[];
  /** References and non-import edges. */
  uses: readonly Use[];
  /** Classes and enums read by a computed member name (dynamicMemberTargets). */
  dynamic: ReadonlySet<string>;
  entryPoints: readonly EntryPointFact[];
}

/**
 * Files a package.json exposes to other packages: main, module, types, exports and browser (not bin or scripts).
 * A "private": true package is never published, so it has none: its entries are reached only from its own code.
 */
function publicEntries(m: Manifest, known: ReadonlySet<string>): string[] {
  if (m.json.private === true) return [];
  const named = [...strings(m.json.main), ...strings(m.json.module), ...strings(m.json.types), ...strings(m.json.exports), ...strings(m.json.browser)];
  return named.map((p) => sourceOf(m.dir, p, known)).filter((p): p is string => p !== null);
}

interface MemberContext {
  ws: Workspace;
  facts: Facts;
  config: RulesConfig;
  languages: ReadonlyMap<string, Language>;
  pkgs: readonly Manifest[];
  known: ReadonlySet<string>;
  /** Files unused:file reports; their members are not reported again. */
  unreachable: ReadonlySet<string>;
}

interface Candidate {
  member: SymbolFact;
  container: SymbolFact;
  language: Language;
}

/**
 * unused:class-member and unused:enum-member: a member is unused when no reference fact or edge points to it from
 * outside its own body. Exempt: overrides and implementations (either side of an overrides edge), decorated members and
 * the public members of decorated classes (framework-managed), lifecycle and protocol names, Python dunders, constructors,
 * public members of exported classes a package.json exposes, and every member of a class or enum read by a computed
 * name. Java, C#, Kotlin and Python: only non-public members, and only when the name occurs nowhere else in a file of
 * the language, since a use the scope resolver cannot bind leaves no fact.
 */
function memberFindings(ctx: MemberContext): FindingFact[] {
  const { facts, config } = ctx;
  const classRule = config.unusedClassMember;
  const enumRule = config.unusedEnumMember;
  if (!classRule && !enumRule) return [];
  const symbols = facts.symbols;
  const byId = new Map(symbols.map((s) => [s.id, s]));
  const dynamic = facts.dynamic;
  const inside = (fromId: string, id: string) => fromId === id || fromId.startsWith(`${id}.`);
  const used = new Set<string>();
  const overriding = new Set<string>();
  for (const u of facts.uses) {
    if (u.source === "edge" && u.kind === "overrides") {
      overriding.add(u.fromId);
      overriding.add(u.toId);
    } else if (!inside(u.fromId, u.toId)) used.add(u.toId);
  }
  for (const ep of facts.entryPoints) used.add(ep.symbolId);
  const publicFiles = new Set(ctx.pkgs.flatMap((m) => publicEntries(m, ctx.known)));
  // an exported class is public API when a public entry declares or re-exports it
  const publicApi = new Set<string>();
  for (const s of symbols) if (s.exported && publicFiles.has(s.file)) publicApi.add(s.id);
  for (const u of facts.uses) if (u.source === "ref" && u.kind === "import" && publicFiles.has(u.file)) publicApi.add(u.toId);

  const candidates: Candidate[] = [];
  for (const s of symbols) {
    if (!MEMBER_KINDS.has(s.kind) || DECLARATION.test(s.file) || ctx.unreachable.has(s.file)) continue;
    const language = ctx.languages.get(s.file);
    if (language === undefined || !MEMBER_LANGUAGES.has(language)) continue;
    const pid = parentId(s);
    const container = pid === null ? undefined : byId.get(pid);
    if (!container || (container.kind !== "class" && container.kind !== "enum")) continue;
    if (container.kind === "enum" ? !enumRule : !classRule) continue;
    if (dynamic.has(container.id) || overriding.has(s.id) || s.decorators.length > 0) continue;
    if (LIFECYCLE_MEMBERS.has(s.name) || DUNDER.test(s.name) || s.name === container.name) continue;
    if (!isTypeScriptFamily(language) && s.exported) continue;
    if (s.exported && (container.decorators.length > 0 || publicApi.has(container.id))) continue;
    candidates.push({ member: s, container, language });
  }

  // members sharing a name in one class (a getter and its setter, Java overloads) are used together
  const usedNames = new Set<string>();
  for (const s of symbols) {
    const pid = parentId(s);
    if (pid !== null && used.has(s.id)) usedNames.add(`${pid}\0${s.name}`);
  }
  const unused = candidates.filter((c) => !used.has(c.member.id) && !usedNames.has(`${c.container.id}\0${c.member.name}`));

  const out: FindingFact[] = [];
  const mentioned = mentionIndex(ctx, unused.filter((c) => !isTypeScriptFamily(c.language)));
  for (const c of unused) {
    if (!isTypeScriptFamily(c.language) && mentioned(c)) continue;
    const isEnum = c.container.kind === "enum";
    const ruleId = isEnum ? "unused:enum-member" : "unused:class-member";
    const severity = isEnum ? enumRule!.severity : classRule!.severity;
    const what = isEnum ? "enum member" : c.member.kind === "field" ? "property" : "method";
    const loc = { file: c.member.file, startLine: c.member.range.startLine, endLine: c.member.range.startLine };
    const typed = isTypeScriptFamily(c.language);
    out.push({
      id: findingId(ruleId, loc, [c.member.id]),
      ruleId,
      severity,
      message: `${what} ${c.member.name} of ${c.container.kind} ${c.container.name} is never used: remove it`,
      location: loc,
      evidence: {
        symbol: displayTarget(c.member.id),
        container: displayTarget(c.container.id),
        kind: c.member.kind,
        provenance: { source: typed ? "type" : "scope", confidence: typed ? 0.9 : 0.75, detail: typed ? MEMBER_CAVEAT : `${MEMBER_CAVEAT}; the name occurs nowhere else in ${c.language} files` },
      },
    });
  }
  return out;
}

/** Words of a text, as a set. */
function wordsOf(text: string): Set<string> {
  return new Set(text.match(WORD) ?? []);
}

function dirOf(file: string): string {
  const slash = file.lastIndexOf("/");
  return slash < 0 ? "" : file.slice(0, slash);
}

/**
 * unused:export for Go and Python. Go: an exported (capitalized) top-level function or type that no file of another
 * package references and whose name no Go file of another package mentions; skipped are package main, tests,
 * generated files, main/init/Test*, Benchmark*, Example*, Fuzz*, and every package of a module without a main package
 * (a library whose exports are its API) except its internal/ packages. Python: a public top-level function or class
 * (no leading underscore, no decorator, not in __all__) that no other file references and whose name no other Python
 * file or config file mentions; entry files and files no entry reaches are skipped.
 */
function syntaxExports(ws: Workspace, facts: Facts, severity: FindingFact["severity"], skip: ReadonlySet<string>, all: readonly string[]): FindingFact[] {
  const languages = facts.languages;
  const text = new Map<string, string>();
  const read = (f: string) => {
    let t = text.get(f);
    if (t === undefined) text.set(f, (t = readText(ws, f) ?? ""));
    return t;
  };
  const goFiles = [...languages].filter(([, l]) => l === "go").map(([f]) => f);
  const pyFiles = [...languages].filter(([, l]) => l === "python").map(([f]) => f);
  if (goFiles.length === 0 && pyFiles.length === 0) return [];

  // Go: the scope of a use is the package (its directory); a module without a main package is a library
  const goPackage = (f: string) => GO_PACKAGE.exec(read(f))?.[1];
  const modules = all.filter((f) => f === "go.mod" || f.endsWith("/go.mod")).map((f) => dirOf(f));
  const moduleOf = (f: string) => modules.filter((m) => m === "" || f.startsWith(`${m}/`)).sort((a, b) => b.length - a.length)[0];
  const applications = new Set(goFiles.filter((f) => !f.endsWith("_test.go") && goPackage(f) === "main").map(moduleOf));
  const goChecked = (f: string) => {
    if (f.endsWith("_test.go") || goPackage(f) === "main" || GO_GENERATED.test(read(f))) return false;
    return applications.has(moduleOf(f)) || /(^|\/)internal\//.test(f);
  };
  const scopeOf = (f: string) => (languages.get(f) === "go" ? dirOf(f) : f);

  const candidates = facts.symbols.filter((s) => {
    if (!s.exported || !SYNTAX_EXPORT_KINDS.has(s.kind) || s.id.slice(s.file.length + 1).includes(".") || skip.has(s.file)) return false;
    const lang = languages.get(s.file);
    if (lang === "go") return !GO_RESERVED.test(s.name) && goChecked(s.file);
    if (lang !== "python" || s.decorators.length > 0) return false;
    const listed = PY_ALL.exec(read(s.file))?.[1];
    return !(listed && new RegExp(`["']${s.name}["']`).test(listed));
  });
  if (candidates.length === 0) return [];
  const byId = new Map(candidates.map((s) => [s.id, s]));
  const used = new Set<string>();
  const use = (toId: string, file: string) => {
    const s = byId.get(toId);
    if (s && scopeOf(file) !== scopeOf(s.file)) used.add(toId);
  };
  for (const u of facts.uses) use(u.toId, u.file);
  for (const ep of facts.entryPoints) used.add(ep.symbolId);

  // a use the resolver cannot bind leaves no fact: a mention of the name where a use would be counts as one
  const names = new Set(candidates.filter((s) => !used.has(s.id)).map((s) => s.name));
  const mentionedIn = new Map<string, string[]>();
  if (names.size > 0) {
    for (const f of [...goFiles, ...pyFiles, ...all.filter((x) => PY_CONFIG.test(x))]) {
      for (const w of wordsOf(read(f))) if (names.has(w)) mentionedIn.set(w, [...(mentionedIn.get(w) ?? []), f]);
    }
  }
  const mentionedElsewhere = (s: SymbolFact) => {
    const go = languages.get(s.file) === "go";
    return (mentionedIn.get(s.name) ?? []).some((f) => (go ? languages.get(f) === "go" : languages.get(f) !== "go") && scopeOf(f) !== scopeOf(s.file));
  };

  const out: FindingFact[] = [];
  for (const s of candidates) {
    if (used.has(s.id) || mentionedElsewhere(s)) continue;
    const go = languages.get(s.file) === "go";
    const loc = { file: s.file, startLine: s.range.startLine, endLine: s.range.startLine };
    const what = s.kind === "class" ? "type" : "function";
    out.push({
      id: findingId("unused:export", loc, [s.id]),
      ruleId: "unused:export",
      severity,
      message: go
        ? `${what} ${s.name} is exported from package ${dirOf(s.file) || "."} but no other package uses it: unexport it, or remove it if nothing uses it`
        : `${what} ${s.name} is public in ${s.file} but no other file uses it: make it private (_${s.name}), or remove it if nothing uses it`,
      location: loc,
      evidence: { symbol: displayTarget(s.id), kind: s.kind, provenance: { source: "scope", confidence: 0.75, detail: SYNTAX_EXPORT_CAVEAT } },
    });
  }
  return out;
}

/** For the tree-sitter languages: whether a candidate's name occurs in a file of its language (Java and Kotlin together) outside its own lines. */
function mentionIndex(ctx: MemberContext, guarded: readonly Candidate[]): (c: Candidate) => boolean {
  const family = (l: Language | undefined) => (l !== undefined && JVM.has(l) ? "jvm" : l);
  const names = new Set(guarded.map((c) => c.member.name));
  const families = new Set(guarded.map((c) => family(c.language)));
  const seen = new Map<string, { file: string; line: number }[]>();
  if (names.size > 0) {
    for (const [file, language] of ctx.languages) {
      if (!families.has(family(language))) continue;
      (readText(ctx.ws, file) ?? "").split("\n").forEach((text, i) => {
        for (const m of text.matchAll(WORD)) {
          if (!names.has(m[0])) continue;
          const list = seen.get(m[0]) ?? [];
          list.push({ file, line: i + 1 });
          seen.set(m[0], list);
        }
      });
    }
  }
  return (c) =>
    (seen.get(c.member.name) ?? []).some(
      (o) =>
        family(ctx.languages.get(o.file)) === family(c.language) &&
        !(o.file === c.member.file && o.line >= c.member.range.startLine && o.line <= c.member.range.endLine),
    );
}

export function unusedFindings(ws: Workspace, store: Store, config: RulesConfig): FindingFact[] {
  const { unusedExport, unusedFile, unusedDependency, unusedClassMember, unusedEnumMember } = config;
  if (!unusedExport && !unusedFile && !unusedDependency && !unusedClassMember && !unusedEnumMember) return [];
  const all = workspaceFiles(ws);
  const known = new Set(all);
  const tests = new RegExp(config.testFiles);
  const extra = config.entries.map((r) => new RegExp(r));
  const pkgs = manifests(ws, all);
  const indexed = store.listFiles();
  const facts: Facts = {
    files: indexed,
    languages: new Map(indexed.map((f) => [f.path, f.language])),
    symbols: store.listSymbols(),
    uses: store.listUses(),
    dynamic: new Set(dynamicMemberTargets(store)),
    entryPoints: store.listEntryPoints(),
  };
  const edges = importEdges(store.listEdges("imports"));
  const analyzed = new Set(facts.symbols.filter((s) => s.kind === "module").map((s) => s.file));
  const files = indexed.filter((f) => analyzed.has(f.path) && (isTypeScriptFamily(f.language) || f.language === "python"));

  const configs = new Map<string, ConfigFacts>();
  for (const path of all.filter((f) => CONFIG_FILE.test(f) && !f.endsWith("/package.json") && f !== "package.json")) {
    const facts = configFacts(path, readText(ws, path) ?? "", known);
    if (facts) configs.set(path, facts);
  }
  const entries = new Set<string>([...pkgs.flatMap((m) => manifestEntries(m, known)), ...pyprojectEntries(ws, all, known), ...[...configs.values()].flatMap((c) => c.entries)]);
  for (const ep of facts.entryPoints) entries.add(ep.symbolId.slice(0, ep.symbolId.indexOf("#")));
  for (const f of files) {
    const script = f.language === "python" && MAIN_GUARD.test(readText(ws, f.path) ?? "");
    if (script || tests.test(f.path) || DEFAULT_ENTRIES.test(f.path) || extra.some((re) => re.test(f.path))) entries.add(f.path);
  }

  const next = new Map<string, string[]>();
  for (const e of edges) {
    if (!e.toFile || e.toFile === e.from) continue;
    const list = next.get(e.from);
    if (list) list.push(e.toFile);
    else next.set(e.from, [e.toFile]);
  }
  const reached = new Set(entries);
  const queue = [...entries];
  while (queue.length > 0) for (const to of next.get(queue.pop()!) ?? []) if (!reached.has(to)) reached.add(to), queue.push(to);
  const unreachable = files.filter((f) => !reached.has(f.path)).map((f) => f.path);
  const entryCount = entries.size;

  const out: FindingFact[] = [];
  if (unusedFile) {
    for (const file of unreachable) {
      const loc = { file, startLine: 1, endLine: 1 };
      out.push({
        id: findingId("unused:file", loc, [`${file}#${MODULE_NAME}`]),
        ruleId: "unused:file",
        severity: unusedFile.severity,
        message: `${file} is not reached through imports from any entry file (${entryCount} entry files: package.json entries and scripts, entry points, tests, conventional names, files tool configs name, entries in .skim-rules.yaml)`,
        location: loc,
        evidence: { file, importedBy: edges.filter((e) => e.toFile === file && e.from !== file).map((e) => e.from).sort(), provenance: { source: "rule", confidence: 0.8, detail: UNUSED_CAVEAT } },
      });
    }
  }

  if (unusedExport) {
    const fileOf = new Map(facts.symbols.map((s) => [s.id, s.file]));
    const used = new Set<string>();
    for (const u of facts.uses) if (u.file !== fileOf.get(u.toId)) used.add(u.toId);
    for (const ep of facts.entryPoints) used.add(ep.symbolId);
    const skip = new Set([...entries, ...unreachable]);
    out.push(...syntaxExports(ws, facts, unusedExport.severity, skip, all));
    const reportable = new Set(files.filter((f) => isTypeScriptFamily(f.language)).map((f) => f.path));
    for (const s of facts.symbols) {
      if (!s.exported || !EXPORT_KINDS.has(s.kind) || s.id.slice(s.file.length + 1).includes(".")) continue;
      if (!reportable.has(s.file) || skip.has(s.file) || DECLARATION.test(s.file) || used.has(s.id)) continue;
      const loc = { file: s.file, startLine: s.range.startLine, endLine: s.range.startLine };
      out.push({
        id: findingId("unused:export", loc, [s.id]),
        ruleId: "unused:export",
        severity: unusedExport.severity,
        message: `${s.kind} ${s.name} is exported from ${s.file} but no other file uses it: remove the export, or the code if nothing uses it`,
        location: loc,
        evidence: { symbol: displayTarget(s.id), kind: s.kind, provenance: { source: "type", confidence: 0.9, detail: UNUSED_CAVEAT } },
      });
    }
  }

  if (unusedDependency) {
    for (const m of pkgs) {
      const owned = (file: string) => file.startsWith(m.dir) && !pkgs.some((o) => o !== m && o.dir.length > m.dir.length && o.dir.startsWith(m.dir) && file.startsWith(o.dir));
      const imported = new Set(edges.filter((e) => e.toPackage !== undefined && owned(e.from)).map((e) => e.toPackage!));
      for (const f of all.filter((f) => STYLESHEET.test(f) && owned(f))) for (const s of (readText(ws, f) ?? "").matchAll(STYLE_IMPORT)) imported.add(packageName(s[1]!));
      const absDir = dirname(ws.absPath(m.path));
      const options = tsconfigOptions(join(absDir, "tsconfig.json"));
      const tsTypes = strings(options.types);
      const jsx = ts.convertCompilerOptionsFromJson({ jsx: options.jsx }, absDir).options.jsx;
      if (jsx !== undefined && JSX_RUNTIME.has(jsx) && all.some((f) => /\.[jt]sx$/.test(f) && owned(f))) imported.add(typeof options.jsxImportSource === "string" ? options.jsxImportSource : "react");
      const words = new Set(scriptWords(m.json));
      const named = new Set([...configs].filter(([f]) => owned(f)).flatMap(([, c]) => c.packages));
      const bins = (pkg: string): string[] => {
        const json = readJson(join(absDir, "node_modules", pkg, "package.json"));
        // the unscoped name is the bin of most CLI packages, and the only one known when node_modules is not installed
        if (!json || typeof json.bin === "string") return [pkg.replace(/^@[^/]+\//, "")];
        return keysOf(json, "bin");
      };
      const isUsed = (pkg: string): boolean => {
        if (imported.has(pkg) || tsTypes.includes(pkg)) return true;
        const typed = /^@types\/(.+)$/.exec(pkg)?.[1];
        if (typed !== undefined) {
          const of = typed.includes("__") ? `@${typed.replace("__", "/")}` : typed;
          if (isUsed(of) || tsTypes.includes(typed) || (typed === "node" && [...imported].some((p) => p.startsWith("node:")))) return true;
        }
        return words.has(pkg) || bins(pkg).some((b) => words.has(b)) || named.has(pkg);
      };
      for (const field of DEPENDENCY_FIELDS) {
        for (const pkg of keysOf(m.json, field).sort()) {
          if (isUsed(pkg)) continue;
          const line = lineOfKey(m.text, pkg);
          const loc = { file: m.path, startLine: line, endLine: line };
          out.push({
            id: findingId("unused:dependency", loc, [`ext:${pkg}#${MODULE_NAME}`]),
            ruleId: "unused:dependency",
            severity: unusedDependency.severity,
            message: `${pkg} is listed in ${field} of ${m.path} but no file imports it, no script runs it and no config file names it`,
            location: loc,
            evidence: { package: pkg, field, manifest: m.path, provenance: { source: "rule", confidence: 0.8, detail: UNUSED_CAVEAT } },
          });
        }
      }
    }
  }
  out.push(...memberFindings({ ws, facts, config, languages: facts.languages, pkgs, known, unreachable: new Set(unreachable) }));
  return out;
}
