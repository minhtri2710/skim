import { existsSync, readFileSync } from "node:fs";
import { join, posix } from "node:path";
import { Database } from "bun:sqlite";

type Category = "taint" | "architecture" | "unused" | "idempotency" | "other";

/** One reported finding in the common schema; file is relative to the target root. */
export interface Finding {
  tool: string;
  target: string;
  category: Category;
  rule: string;
  file: string;
  line: number;
}

/** Rule families each analyzer has; null: every family. Entries outside a tool's scope are left out of its in-scope tally. */
export const SCOPE: Record<string, ReadonlySet<string> | null> = {
  skim: null,
  semgrep: new Set(["sql-injection", "command-injection", "xss", "path-traversal", "code-injection", "ssrf", "open-redirect", "deserialization"]),
  knip: new Set(["unused-file", "unused-export", "unused-dependency", "unused-enum-member", "circular"]),
  "dependency-cruiser": new Set(["forbidden-layer", "circular", "dev-dependency", "unused-file"]),
};

export const inScope = (tool: string, rule: string) => {
  const s = SCOPE[tool];
  return s === null || s === undefined || s.has(rule);
};

/** A call-graph neighbour: a callee's definition, or a caller's call site (name: the enclosing function). */
export interface GraphHit {
  name: string;
  file: string;
  line: number;
}

/** Name for code outside any function: skim's <module>, srcwalk's <top-level>, codegraph's file node. */
const MODULE_CALLER = "<module>";

const TAINT_BY_CWE: Record<number, string> = {
  89: "sql-injection",
  78: "command-injection",
  77: "command-injection",
  79: "xss",
  22: "path-traversal",
  94: "code-injection",
  95: "code-injection",
  918: "ssrf",
  601: "open-redirect",
  502: "deserialization",
};

export const CWE_BY_TAINT_RULE: Record<string, number> = {
  "sql-injection": 89,
  "command-injection": 78,
  xss: 79,
  "path-traversal": 22,
};

/** Text after the first "{" or "[": some CLIs print a notice before their JSON. */
function json(text: string): unknown {
  const start = text.search(/[[{]/);
  if (start < 0) throw new Error(`no JSON in output: ${text.slice(0, 200)}`);
  return JSON.parse(text.slice(start));
}

const clean = (file: string) => posix.normalize(file.replaceAll("\\", "/")).replace(/^\.\//, "");

// ------------------------------------------------------------------ skim

function skimRule(ruleId: string): { category: Category; rule: string } {
  if (ruleId.startsWith("taint:")) return { category: "taint", rule: ruleId.slice("taint:".length) };
  if (ruleId === "layers" || ruleId === "allowed" || ruleId.startsWith("forbidden:") || ruleId.startsWith("reachable:")) return { category: "architecture", rule: "forbidden-layer" };
  if (ruleId === "no-circular") return { category: "architecture", rule: "circular" };
  if (ruleId === "dev-in-prod") return { category: "architecture", rule: "dev-dependency" };
  if (ruleId.startsWith("unused:")) return { category: "unused", rule: `unused-${ruleId.slice("unused:".length)}` };
  if (ruleId === "idempotency") return { category: "idempotency", rule: "idempotency" };
  return { category: "other", rule: ruleId };
}

export function skimFindings(stdout: string, target: string): Finding[] {
  const out = json(stdout) as { data: { findings: { ruleId: string; location: { file: string; startLine: number } }[] } };
  return out.data.findings.map((f) => ({ tool: "skim", target, ...skimRule(f.ruleId), file: clean(f.location.file), line: f.location.startLine }));
}

/** Definition line of a skim display target (<file>:<qualifiedName>), read from the project's index. */
export class SkimSymbols {
  private readonly db: Database;
  constructor(root: string) {
    this.db = new Database(join(root, ".skim", "skim.db"), { readonly: true });
  }
  line(target: string): number | null {
    const i = target.indexOf(":");
    const row = this.db.query<{ start_line: number }, [string]>("SELECT start_line FROM symbols WHERE id = ?").get(`${target.slice(0, i)}#${target.slice(i + 1)}`);
    return row?.start_line ?? null;
  }
  functions(): { id: string; name: string; kind: string; file: string; line: number }[] {
    return this.db
      .query<{ id: string; name: string; kind: string; file: string; start_line: number }, []>("SELECT id, name, kind, file, start_line FROM symbols WHERE kind IN ('function', 'method')")
      .all()
      .map((r) => ({ id: r.id, name: r.name, kind: r.kind, file: r.file, line: r.start_line }));
  }
  close(): void {
    this.db.close();
  }
}

interface SkimEdge {
  target: string;
  via: { line: number } | null;
}

export function skimCallees(stdout: string, symbols: SkimSymbols): GraphHit[] {
  const out = json(stdout) as { data: SkimEdge[] };
  return out.data.map((e) => {
    const i = e.target.indexOf(":");
    return { name: e.target.slice(i + 1).split(".").pop()!, file: e.target.slice(0, i), line: symbols.line(e.target) ?? 0 };
  });
}

export function skimCallers(stdout: string): GraphHit[] {
  const out = json(stdout) as { data: SkimEdge[] };
  return out.data.filter((e) => e.via !== null).map((e) => {
    const i = e.target.indexOf(":");
    const name = e.target.slice(i + 1);
    return { name: name === "<module>" ? MODULE_CALLER : name, file: e.target.slice(0, i), line: e.via!.line };
  });
}

// ------------------------------------------------------------------ semgrep

function semgrepCwes(metadata: { cwe?: string | string[] } | undefined): number[] {
  const cwe = metadata?.cwe;
  const texts = cwe === undefined ? [] : Array.isArray(cwe) ? cwe : [cwe];
  return texts.flatMap((t) => [...t.matchAll(/CWE-(\d+)/g)].map((m) => Number(m[1])));
}

interface SemgrepResult {
  check_id: string;
  path: string;
  start: { line: number };
  extra: { metadata?: { cwe?: string | string[] } };
}

export function semgrepResults(stdout: string): { results: SemgrepResult[]; errors: unknown[] } {
  return json(stdout) as { results: SemgrepResult[]; errors: unknown[] };
}

const COMMAND_RULE = /command|exec|subprocess|shell|os-system|system-call|child-process|process-builder|runtime/i;

/**
 * Taint family of a semgrep result from its CWE metadata. Several command-execution rules carry the generic code
 * injection CWE-94 (Go's dangerous-exec-command, for one); a CWE-94/95 result whose rule id names command execution
 * counts as command injection.
 */
export function semgrepFamily(r: SemgrepResult): string | null {
  const families = semgrepCwes(r.extra.metadata).map((c) => TAINT_BY_CWE[c]).filter((f): f is string => f !== undefined);
  const family = families.find((f) => f !== "code-injection") ?? families[0] ?? null;
  return family === "code-injection" && COMMAND_RULE.test(r.check_id.slice(r.check_id.lastIndexOf(".") + 1)) ? "command-injection" : family;
}

/** Rule id as the registry names it: semgrep prefixes rules from a local file with the file's directory, dotted. */
function semgrepRuleId(checkId: string, rulesDir: string): string {
  const prefix = `${rulesDir.split("/").filter((s) => s !== "").join(".")}.`;
  return checkId.startsWith(prefix) ? checkId.slice(prefix.length) : checkId;
}

/** One finding per result: an injection family makes it a taint finding, anything else is "other". */
export function semgrepFindings(stdout: string, target: string, rulesDir: string): Finding[] {
  return semgrepResults(stdout).results.map((r) => {
    const family = semgrepFamily(r);
    return family
      ? { tool: "semgrep", target, category: "taint", rule: family, file: clean(r.path), line: r.start.line }
      : { tool: "semgrep", target, category: "other", rule: semgrepRuleId(r.check_id, rulesDir), file: clean(r.path), line: r.start.line };
  });
}

/** Drops repeats of the same rule family at the same place (several semgrep rules often fire on one line). */
export function dedupe(findings: readonly Finding[]): Finding[] {
  return [...new Map(findings.map((f) => [`${f.tool}\0${f.target}\0${f.category}\0${f.rule}\0${f.file}\0${f.line}`, f])).values()];
}

// ------------------------------------------------------------------ knip

interface KnipItem {
  name: string;
  line?: number;
}
interface KnipIssue {
  file: string;
  [type: string]: unknown;
}

const KNIP_RULE: Record<string, string> = {
  files: "unused-file",
  exports: "unused-export",
  types: "unused-export",
  nsExports: "unused-export",
  nsTypes: "unused-export",
  enumMembers: "unused-enum-member",
  dependencies: "unused-dependency",
  devDependencies: "unused-dependency",
  optionalPeerDependencies: "unused-dependency",
};

export function knipFindings(stdout: string, target: string): Finding[] {
  const out = json(stdout) as { issues: KnipIssue[] };
  const found: Finding[] = [];
  for (const issue of out.issues) {
    for (const [type, value] of Object.entries(issue)) {
      if (type === "file" || !Array.isArray(value)) continue;
      if (type === "cycles") {
        for (const cycle of value as KnipItem[][]) found.push({ tool: "knip", target, category: "architecture", rule: "circular", file: clean(issue.file), line: cycle[0]?.line ?? 1 });
        continue;
      }
      const rule = KNIP_RULE[type];
      for (const item of value as KnipItem[]) {
        found.push(
          rule
            ? { tool: "knip", target, category: "unused", rule, file: clean(issue.file), line: rule === "unused-file" ? 1 : (item.line ?? 1) }
            : { tool: "knip", target, category: "other", rule: `knip:${type}`, file: clean(issue.file), line: item.line ?? 1 },
        );
      }
    }
  }
  return found;
}

// ------------------------------------------------------------------ dependency-cruiser

interface CruiseOutput {
  modules: { source: string; dependencies: { resolved: string; module: string }[] }[];
  summary: { violations: { from: string; to: string; rule: { name: string } }[] };
}

/** Rule names of the bench configs (corpus/configs/*): layer-* rules are the forbidden-layer family. */
function cruiseRule(name: string): { category: Category; rule: string } {
  if (name.startsWith("layer-")) return { category: "architecture", rule: "forbidden-layer" };
  if (name === "no-circular") return { category: "architecture", rule: "circular" };
  if (name === "not-to-dev-dep") return { category: "architecture", rule: "dev-dependency" };
  if (name === "no-orphans") return { category: "unused", rule: "unused-file" };
  return { category: "other", rule: `depcruise:${name}` };
}

/** Line of the import of spec in file: dependency-cruiser reports modules, not lines; the first line naming the specifier in quotes stands in. */
function importLine(root: string, file: string, spec: string): number {
  const path = join(root, file);
  if (!existsSync(path)) return 1;
  const lines = readFileSync(path, "utf8").split("\n");
  const i = lines.findIndex((l) => l.includes(`"${spec}"`) || l.includes(`'${spec}'`));
  return i < 0 ? 1 : i + 1;
}

export function cruiseFindings(stdout: string, target: string, root: string): Finding[] {
  const out = json(stdout) as CruiseOutput;
  const specOf = new Map(out.modules.flatMap((m) => m.dependencies.map((d) => [`${m.source}\0${d.resolved}`, d.module] as const)));
  return out.summary.violations.map((v) => {
    const mapped = cruiseRule(v.rule.name);
    const orphan = v.rule.name === "no-orphans";
    const spec = specOf.get(`${v.from}\0${v.to}`);
    return { tool: "dependency-cruiser", target, ...mapped, file: clean(v.from), line: orphan || spec === undefined ? 1 : importLine(root, v.from, spec) };
  });
}

// ------------------------------------------------------------------ codegraph

interface CodegraphNode {
  name: string;
  kind?: string;
  filePath: string;
  startLine: number;
  lines?: number[];
  relationships?: string[];
}
interface CodegraphOutput {
  definitions?: { definition: CodegraphNode; callees?: CodegraphNode[]; callers?: CodegraphNode[] }[];
}

/** Definitions of the queried name in file, nearest to line when given. */
function codegraphDefinitions(stdout: string, file: string, line: number | null) {
  const out = json(stdout) as CodegraphOutput;
  const defs = (out.definitions ?? []).filter((d) => clean(d.definition.filePath) === file);
  if (line === null || defs.length <= 1) return defs;
  const best = Math.min(...defs.map((d) => Math.abs(d.definition.startLine - line)));
  return defs.filter((d) => Math.abs(d.definition.startLine - line) === best);
}

export function codegraphCallees(stdout: string, file: string): GraphHit[] {
  return codegraphDefinitions(stdout, file, null).flatMap((d) => (d.callees ?? []).map((c) => ({ name: c.name, file: clean(c.filePath), line: c.startLine })));
}

/** Callers with a calls relationship; a file node that only imports the symbol is not a caller. */
export function codegraphCallers(stdout: string, file: string, line: number): GraphHit[] {
  return codegraphDefinitions(stdout, file, line).flatMap((d) =>
    (d.callers ?? [])
      .filter((c) => c.relationships === undefined || c.relationships.includes("calls"))
      .flatMap((c) =>
        (c.lines && c.lines.length > 0 ? c.lines : [c.startLine]).map((l) => ({ name: c.kind === "file" ? MODULE_CALLER : c.name, file: clean(c.filePath), line: l })),
      ),
  );
}

// ------------------------------------------------------------------ srcwalk (text output, no JSON mode)

/** Resolved callees: "  name   path:start-end  signature"; unresolved call sites are not edges. */
export function srcwalkCallees(stdout: string): GraphHit[] {
  const hits: GraphHit[] = [];
  for (const line of stdout.split("\n")) {
    const m = /^ {2}(\S+)\s+(\S+?):(\d+)(?:-\d+)?(?:\s|$)/.exec(line);
    if (m) hits.push({ name: m[1]!, file: clean(m[2]!), line: Number(m[3]) });
  }
  return hits;
}

/**
 * Direct callers up to the 2nd-hop impact section, in either layout: "  [fn] name path:line ..." or, grouped by file,
 * "  path [n call sites]" followed by "    [fn] name :line ...".
 */
export function srcwalkCallers(stdout: string): GraphHit[] {
  const hits: GraphHit[] = [];
  let group: string | null = null;
  for (const line of stdout.split("\n")) {
    if (line.startsWith("──")) break;
    const header = /^\s+(\S+)\s+\[\d+ call sites?\]/.exec(line);
    if (header) {
      group = clean(header[1]!);
      continue;
    }
    const name = (n: string) => (n === "<top-level>" ? MODULE_CALLER : n);
    const grouped = /^\s+\[[^\]]+\]\s+(\S+)\s+:(\d+)\b/.exec(line);
    if (grouped && group !== null) {
      hits.push({ name: name(grouped[1]!), file: group, line: Number(grouped[2]) });
      continue;
    }
    const flat = /^\s+\[[^\]]+\]\s+(\S+)\s+(\S+?):(\d+)\b/.exec(line);
    if (flat) {
      group = null;
      hits.push({ name: name(flat[1]!), file: clean(flat[2]!), line: Number(flat[3]) });
    }
  }
  return hits;
}

/** The offset of srcwalk's next page ("+N more → srcwalk ... --offset K"), or null on the last page. */
export function srcwalkNextOffset(stdout: string): number | null {
  const m = /^\+\d+ more → .*--offset (\d+)/m.exec(stdout);
  return m ? Number(m[1]) : null;
}
