import { readFileSync } from "node:fs";
import { loadProject, type Project } from "../extract/program.ts";
import { isTypeScriptFamily, languageOf } from "../lang/registry.ts";
import type { EffectFact, SymbolFact } from "../model.ts";
import { discoverFiles, type Workspace } from "../workspace/workspace.ts";
import { callsAt, conditionsOf, flowMap, intraSlice, scopeOf, type Condition, type FlowNode, type IntraSlice } from "./intra.ts";

/** Caveat for symbols whose language has no statement-level analysis. */
export const SYNTAX_ONLY_CAVEAT = "statement slices and flow maps are TS/JS-only: this file is analyzed at syntax level (symbols, imports, calls by name)";

/**
 * Source access for slices: snippets from the indexed files, and the compiler-backed intra analyses (loaded per
 * project on first use). The intra analyses exist for TS/JS only; for other languages they return nothing.
 */
export class SourceView {
  private readonly projects = new Map<string, Project>();
  private readonly texts = new Map<string, string[]>();

  constructor(readonly workspace: Workspace) {}

  private lines(file: string): string[] {
    let lines = this.texts.get(file);
    if (!lines) {
      try {
        lines = readFileSync(this.workspace.absPath(file), "utf8").split(/\r?\n/);
      } catch {
        lines = [];
      }
      this.texts.set(file, lines);
    }
    return lines;
  }

  /** Lines start..end of a file, each prefixed with its line number. */
  snippet(file: string, start: number, end: number): string {
    const lines = this.lines(file);
    const out: string[] = [];
    for (let n = start; n <= Math.min(end, lines.length); n++) out.push(`${n}| ${lines[n - 1]}`);
    return out.join("\n");
  }

  /** The TypeScript project owning a file, loaded once per workspace project. */
  loaded(file: string): Project {
    const wp = this.workspace.projectOf(file);
    if (!wp) throw new Error(`no workspace project owns ${file}`);
    let project = this.projects.get(wp.name);
    if (!project) {
      project = loadProject(wp, discoverFiles(this.workspace, wp));
      this.projects.set(wp.name, project);
    }
    return project;
  }

  /** True when the file has statement-level analyses (TS/JS). */
  hasStatements(file: string): boolean {
    return isTypeScriptFamily(languageOf(file));
  }

  /** Statement-level backward slice of an effect's call site; undefined outside TS/JS. */
  effectSlice(symbol: SymbolFact, effect: EffectFact): IntraSlice | undefined {
    if (!this.hasStatements(symbol.file)) return undefined;
    const project = this.loaded(symbol.file);
    const sf = project.sourceFile(symbol.file);
    const scope = scopeOf(sf, symbol);
    const call = callsAt(sf, scope, effect.callSite)[0];
    if (!call) throw new Error(`no call at ${symbol.file}:${effect.callSite.startLine}:${effect.callSite.startCol}; re-run skim index`);
    return intraSlice(sf, scope, call, project.checker(symbol.file));
  }

  /** Statement-level backward slices of the outermost calls starting on a line inside the symbol. */
  lineSlices(symbol: SymbolFact, line: number): IntraSlice[] {
    if (!this.hasStatements(symbol.file)) return [];
    const project = this.loaded(symbol.file);
    const sf = project.sourceFile(symbol.file);
    const scope = scopeOf(sf, symbol);
    const calls = callsAt(sf, scope, { startLine: line });
    const outermost = calls.filter((c) => !calls.some((o) => o !== c && o.pos <= c.pos && c.end <= o.end));
    return outermost.map((c) => intraSlice(sf, scope, c, project.checker(symbol.file)));
  }

  /** Conditions deciding whether the first call on a line of the symbol runs; empty when no call starts there. */
  conditions(symbol: SymbolFact, line: number): Condition[] {
    if (!this.hasStatements(symbol.file)) return [];
    const project = this.loaded(symbol.file);
    const sf = project.sourceFile(symbol.file);
    const scope = scopeOf(sf, symbol);
    const call = callsAt(sf, scope, { startLine: line })[0];
    return call ? conditionsOf(sf, scope, call, project.checker(symbol.file)) : [];
  }

  /** Raw text of one line. */
  line(file: string, n: number): string {
    return this.lines(file)[n - 1] ?? "";
  }

  flow(symbol: SymbolFact): FlowNode[] {
    if (!this.hasStatements(symbol.file)) return [];
    const project = this.loaded(symbol.file);
    const sf = project.sourceFile(symbol.file);
    return flowMap(sf, scopeOf(sf, symbol), project.checker(symbol.file));
  }
}
