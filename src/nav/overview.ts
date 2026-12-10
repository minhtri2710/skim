import { depthOf, type Language } from "../lang/registry.ts";
import type { EffectKind } from "../model.ts";
import type { NextStep, Packet, Section } from "../output/packet.ts";
import { displayTarget } from "../slice/target.ts";
import type { NavContext } from "./context.ts";
import { inScope, workspaceFiles } from "./files.ts";

export const OVERVIEW_LIMITS = { dirs: 30, entries: 30, modules: 15 } as const;

interface ProjectOverview {
  name: string;
  path: string;
  files: number;
  languages: { language: Language | "other"; files: number; depth: "types" | "syntax" | "none" | "unindexed" }[];
  directories: { dir: string; files: number }[];
  entryPoints: { target: string; kind: string; detail: string; retryable: boolean }[];
  topModules: { file: string; dependents: number }[];
  effects: { kind: EffectKind; count: number; nonIdempotent: number }[];
}

export interface OverviewData {
  scope: string;
  projects: ProjectOverview[];
}

/** Directory of a logical path at most depth segments below the project prefix. */
function dirOf(file: string, prefix: string, depth: number): string {
  const rest = file.slice(prefix.length).split("/");
  rest.pop();
  return prefix + (rest.length === 0 ? "." : rest.slice(0, depth).join("/"));
}

function count<K>(items: Iterable<K>): Map<K, number> {
  const m = new Map<K, number>();
  for (const k of items) m.set(k, (m.get(k) ?? 0) + 1);
  return m;
}

/** A skeleton of each project: languages, directories, entry points, most-imported modules and side effects. */
export function overview(ctx: NavContext, scope: string): Packet<OverviewData> {
  const all = workspaceFiles(ctx.workspace).filter((f) => inScope(f, scope));
  const indexed = new Map(ctx.store.listFiles().map((f) => [f.path, f]));
  const fanIn = count(
    ctx.store
      .listEdges("imports")
      .filter((e) => !e.toId.startsWith("ext:") && !e.toId.startsWith("unresolved:"))
      .map((e) => `${e.fromId.slice(0, e.fromId.indexOf("#"))}\0${e.toId.slice(0, e.toId.indexOf("#"))}`),
  );
  const dependents = count([...fanIn.keys()].map((k) => k.slice(k.indexOf("\0") + 1)));
  const entries = ctx.store.listEntryPoints();
  const effects = ctx.store.listEffects();
  const projects: ProjectOverview[] = [];
  for (const p of ctx.workspace.projects) {
    const files = all.filter((f) => f.startsWith(p.prefix));
    if (files.length === 0) continue;
    const langs = count<Language | "other">(files.map((f) => indexed.get(f)?.language ?? "other"));
    const ownFiles = new Set(files);
    projects.push({
      name: p.name,
      path: p.path,
      files: files.length,
      languages: [...langs.entries()]
        .map(([language, n]) => ({ language, files: n, depth: language === "other" ? ("unindexed" as const) : depthOf(language) }))
        .sort((a, b) => b.files - a.files || (a.language < b.language ? -1 : 1)),
      directories: [...count(files.map((f) => dirOf(f, p.prefix, 2))).entries()]
        .map(([dir, n]) => ({ dir, files: n }))
        .sort((a, b) => (a.dir < b.dir ? -1 : a.dir > b.dir ? 1 : 0)),
      entryPoints: entries
        .filter((e) => ownFiles.has(e.provenance.file))
        .map((e) => ({ target: displayTarget(e.symbolId), kind: e.kind, detail: e.detail, retryable: e.retryable })),
      topModules: [...dependents.entries()]
        .filter(([f]) => ownFiles.has(f))
        .map(([file, n]) => ({ file, dependents: n }))
        .sort((a, b) => b.dependents - a.dependents || (a.file < b.file ? -1 : 1))
        .slice(0, OVERVIEW_LIMITS.modules),
      effects: [...count(effects.filter((e) => ownFiles.has(e.provenance.file)).map((e) => e.kind)).entries()]
        .map(([kind, n]) => ({ kind, count: n, nonIdempotent: effects.filter((e) => e.kind === kind && !e.idempotent && ownFiles.has(e.provenance.file)).length }))
        .sort((a, b) => (a.kind < b.kind ? -1 : 1)),
    });
  }
  const sections: Section[] = projects.flatMap((p) => {
    const name = p.name === "" ? "" : `${p.name}: `;
    return [
      {
        title: `${name}${p.files} files`,
        priority: 3,
        lines: p.languages.map((l) => `${l.language}: ${l.files} files (${l.depth})`),
      },
      {
        title: `${name}Directories (${p.directories.length})`,
        lines: p.directories.slice(0, OVERVIEW_LIMITS.dirs).map((d) => `${d.dir}/  ${d.files} files`),
      },
      {
        title: `${name}Entry points (${p.entryPoints.length})`,
        priority: 2,
        lines: p.entryPoints.length > 0 ? p.entryPoints.slice(0, OVERVIEW_LIMITS.entries).map((e) => `${e.kind} ${e.detail}${e.retryable ? " (retryable)" : ""}  -> ${e.target}`) : ["none found"],
      },
      {
        title: `${name}Most imported modules`,
        priority: 1,
        lines: p.topModules.length > 0 ? p.topModules.map((m) => `${m.file}  ${m.dependents} dependents`) : ["no internal imports"],
      },
      {
        title: `${name}Side effects`,
        priority: 1,
        lines: p.effects.length > 0 ? p.effects.map((e) => `${e.kind}: ${e.count} call sites, ${e.nonIdempotent} not idempotent`) : ["none found"],
      },
    ];
  });
  const next: NextStep[] = [];
  const first = projects[0];
  if (first?.entryPoints[0]) next.push({ tool: "slice", args: { target: first.entryPoints[0].target, mode: "forward", effects: true } });
  if (first?.topModules[0]) next.push({ tool: "deps", args: { file: first.topModules[0].file } });
  next.push({ tool: "check", args: {} });
  return {
    title: `overview${scope ? ` of ${scope}` : ""}: ${projects.length} project${projects.length === 1 ? "" : "s"}, ${all.length} files`,
    sections: sections.length > 0 ? sections : [{ title: "Projects", lines: [`no files${scope ? ` under ${scope}` : ""}`] }],
    evidence: [],
    caveats: [],
    next,
    data: { scope, projects },
  };
}
