import { moduleId } from "../model.ts";
import type { EvidenceSource, NextStep, Packet, Section } from "../output/packet.ts";
import { normalizeFile, TargetError } from "../slice/target.ts";
import type { NavContext } from "./context.ts";

interface DepEdge {
  file: string;
  /** Import lines in the importing file. */
  lines: number[];
  source: string;
  confidence: number;
}

export interface DepsData {
  file: string;
  language: string;
  imports: DepEdge[];
  external: { module: string; lines: number[] }[];
  unresolved: { specifier: string; lines: number[] }[];
  dependents: DepEdge[];
}

function fileOfModule(id: string): string {
  return id.slice(0, id.indexOf("#"));
}

function group<T extends { lines: number[] }>(map: Map<string, T>, key: string, make: () => T, line: number): void {
  const entry = map.get(key) ?? make();
  if (!entry.lines.includes(line)) entry.lines.push(line);
  map.set(key, entry);
}

/** Import graph around one file, any indexed language: what it imports, external modules, and who imports it. */
export function deps(ctx: NavContext, fileText: string): Packet<DepsData> {
  const file = normalizeFile(fileText, ctx.workspace);
  const fact = ctx.store.getFile(file);
  if (!fact) throw new TargetError(`"${file}" is not an indexed file`);
  const internal = new Map<string, DepEdge>();
  const external = new Map<string, { module: string; lines: number[] }>();
  const unresolved = new Map<string, { specifier: string; lines: number[] }>();
  const evidence: EvidenceSource[] = [];
  for (const e of ctx.store.edgesFrom(moduleId(file))) {
    if (e.kind !== "imports") continue;
    const line = e.provenance.startLine;
    evidence.push({ source: e.provenance.source, confidence: e.provenance.confidence });
    if (e.toId.startsWith("ext:")) {
      const mod = e.toId.slice(4, e.toId.lastIndexOf("#"));
      group(external, mod, () => ({ module: mod, lines: [] }), line);
    } else if (e.toId.startsWith("unresolved:")) {
      const spec = e.toId.slice("unresolved:".length);
      group(unresolved, spec, () => ({ specifier: spec, lines: [] }), line);
    } else {
      const to = fileOfModule(e.toId);
      group(internal, to, () => ({ file: to, lines: [], source: e.provenance.source, confidence: e.provenance.confidence }), line);
    }
  }
  const dependents = new Map<string, DepEdge>();
  for (const e of ctx.store.edgesTo(moduleId(file))) {
    if (e.kind !== "imports") continue;
    const from = fileOfModule(e.fromId);
    evidence.push({ source: e.provenance.source, confidence: e.provenance.confidence });
    group(dependents, from, () => ({ file: from, lines: [], source: e.provenance.source, confidence: e.provenance.confidence }), e.provenance.startLine);
  }
  const sorted = <T>(m: Map<string, T>) => [...m.entries()].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)).map(([, v]) => v);
  const data: DepsData = {
    file,
    language: fact.language,
    imports: sorted(internal),
    external: sorted(external),
    unresolved: sorted(unresolved),
    dependents: sorted(dependents),
  };
  const at = (lines: number[]) => `line${lines.length > 1 ? "s" : ""} ${lines.sort((a, b) => a - b).join(", ")}`;
  const sections: Section[] = [
    { title: `Imports (${data.imports.length})`, priority: 2, lines: data.imports.length > 0 ? data.imports.map((d) => `${d.file}  at ${at(d.lines)} [${d.source} ${d.confidence}]`) : ["none in the project"] },
    { title: `External (${data.external.length})`, priority: 1, lines: data.external.length > 0 ? data.external.map((d) => `${d.module}  at ${at(d.lines)}`) : ["none"] },
    ...(data.unresolved.length > 0 ? [{ title: `Unresolved (${data.unresolved.length})`, lines: data.unresolved.map((d) => `${d.specifier}  at ${at(d.lines)}`) }] : []),
    { title: `Dependents (${data.dependents.length})`, priority: 2, lines: data.dependents.length > 0 ? data.dependents.map((d) => `${d.file}  at ${at(d.lines)} [${d.source} ${d.confidence}]`) : ["no project file imports it"] },
  ];
  const next: NextStep[] = [{ tool: "outline", args: { file } }];
  for (const d of data.dependents.slice(0, 2)) next.push({ tool: "deps", args: { file: d.file } });
  for (const d of data.imports.slice(0, 2)) next.push({ tool: "deps", args: { file: d.file } });
  return {
    title: `deps of ${file} (${fact.language})`,
    sections,
    evidence,
    caveats: fact.language === "typescript" || fact.language === "javascript" ? [] : ["imports of syntax-level languages are resolved from their literal paths"],
    next,
    data,
  };
}
