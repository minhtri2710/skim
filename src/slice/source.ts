import { readFileSync } from "node:fs";
import { loadProject, type Project } from "../extract/program.ts";
import { isTypeScriptFamily, languageOf } from "../lang/registry.ts";
import { loadGrammars, type Grammars } from "../lang/treesitter.ts";
import type { EffectFact, SymbolFact } from "../model.ts";
import { discoverFiles, type Workspace } from "../workspace/workspace.ts";
import { Statements, type Condition, type FlowNode, type IntraSlice } from "./stmt.ts";
import { syntaxUnit } from "./stmt-syntax.ts";
import { tsUnit } from "./stmt-ts.ts";
import { isStatementLanguage, STATEMENT_LANGUAGES } from "./syntax-lang.ts";

/** Caveat for symbols whose language has no statement-level analysis. */
export const NO_STATEMENTS_CAVEAT =
  "statement slices and flow maps cover TS/JS, Python, Go, Java, Rust, C#, Kotlin, Ruby, PHP, Swift, Scala, Dart and C/C++: this file is analyzed at syntax level (symbols, imports, calls through scopes)";

/** Grammars of the languages with statement-level analysis, loaded once per process. */
export function loadStatementGrammars(): Promise<Grammars> {
  return loadGrammars(STATEMENT_LANGUAGES);
}

/**
 * Source access for slices: snippets from the indexed files, and the statement-level analyses (TS/JS through the
 * compiler project, loaded on first use; Python, Go, Java, Rust, C#, Kotlin, Ruby, PHP, Swift, Scala, Dart and C/C++ through tree-sitter).
 * Other
 * languages return nothing.
 */
export class SourceView {
  private readonly projects = new Map<string, Project>();
  private readonly texts = new Map<string, string>();
  private readonly units = new Map<string, Statements>();

  constructor(
    readonly workspace: Workspace,
    private readonly grammars: Grammars,
  ) {}

  private text(file: string): string {
    let text = this.texts.get(file);
    if (text === undefined) {
      try {
        text = readFileSync(this.workspace.absPath(file), "utf8");
      } catch {
        text = "";
      }
      this.texts.set(file, text);
    }
    return text;
  }

  private lines(file: string): string[] {
    return this.text(file).split(/\r?\n/);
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

  /** Drops the compiler projects and statement units (the largest memory skim holds); later reads load them again. */
  release(): void {
    this.projects.clear();
    this.units.clear();
  }

  /** True when the file has statement-level analyses (TS/JS, Python, Go, Java). */
  hasStatements(file: string): boolean {
    const lang = languageOf(file);
    return isTypeScriptFamily(lang) || isStatementLanguage(lang);
  }

  /** The statement unit of a symbol; undefined for languages without statement analysis. */
  private statements(symbol: SymbolFact): Statements | undefined {
    const cached = this.units.get(symbol.id);
    if (cached) return cached;
    const lang = languageOf(symbol.file);
    let unit;
    if (isTypeScriptFamily(lang)) {
      const project = this.loaded(symbol.file);
      unit = tsUnit(project.sourceFile(symbol.file), symbol, project.checker(symbol.file));
    } else if (isStatementLanguage(lang)) {
      const text = this.text(symbol.file);
      const tree = this.grammars.parse(lang, text);
      try {
        unit = syntaxUnit(lang, tree.rootNode, text, symbol);
      } finally {
        tree.delete();
      }
    } else return undefined;
    const st = new Statements(unit);
    this.units.set(symbol.id, st);
    return st;
  }

  /** Statement-level backward slice of an effect's call site; undefined without statement analysis. */
  effectSlice(symbol: SymbolFact, effect: EffectFact): IntraSlice | undefined {
    const st = this.statements(symbol);
    if (!st) return undefined;
    const call = st.callsAt(effect.callSite.startLine, effect.callSite.startCol)[0];
    if (!call) throw new Error(`no call at ${symbol.file}:${effect.callSite.startLine}:${effect.callSite.startCol}; re-run skim index`);
    return st.intraSlice(call);
  }

  /** Statement-level backward slices of the outermost calls starting on a line inside the symbol. */
  lineSlices(symbol: SymbolFact, line: number): IntraSlice[] {
    const st = this.statements(symbol);
    if (!st) return [];
    const calls = st.callsAt(line);
    const outermost = calls.filter((c) => !calls.some((o) => o !== c && o.start <= c.start && c.end <= o.end));
    return outermost.map((c) => st.intraSlice(c));
  }

  /** Conditions deciding whether the first call on a line of the symbol runs; empty when no call starts there. */
  conditions(symbol: SymbolFact, line: number): Condition[] {
    const st = this.statements(symbol);
    const call = st?.callsAt(line)[0];
    return st && call ? st.conditionsOf(call) : [];
  }

  /** Raw text of one line. */
  line(file: string, n: number): string {
    return this.lines(file)[n - 1] ?? "";
  }

  flow(symbol: SymbolFact): FlowNode[] {
    return this.statements(symbol)?.flowMap() ?? [];
  }
}
