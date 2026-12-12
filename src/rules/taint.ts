import { readFileSync } from "node:fs";
import ts from "typescript";
import { languageOf } from "../lang/registry.ts";
import { loadGrammars } from "../lang/treesitter.ts";
import { findingId, type EdgeFact, type FindingFact, type SymbolFact } from "../model.ts";
import { isStatementLanguage } from "../slice/syntax-lang.ts";
import type { TaintHit } from "../slice/taint-model.ts";
import { SyntaxTaintAnalyzer, type CallSites } from "../slice/taint-syntax.ts";
import { hasBody, TsTaintAnalyzer } from "../slice/taint-ts.ts";
import type { SourceView } from "../slice/source.ts";
import { displayTarget } from "../slice/target.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import type { RulesConfig } from "./config.ts";
import { compileTaint } from "./taint-catalog.ts";

const SCOPE_TAINT_CAVEAT = "tree-sitter flow: variables by lexical scope, calls followed along resolved edges (scope or lsp, confidence >= 0.75); other calls pass their arguments' taint through";

/** Resolved call and constructor edges by provenance file and line. */
function callSites(store: Store): CallSites {
  const byLine = new Map<string, EdgeFact[]>();
  for (const e of [...store.listEdges("calls"), ...store.listEdges("instantiates")]) {
    const key = `${e.provenance.file}:${e.provenance.startLine}`;
    const list = byLine.get(key);
    if (list) list.push(e);
    else byLine.set(key, [e]);
  }
  const symbols = new Map(store.listSymbols().map((s) => [s.id, s]));
  return { at: (file, line) => byLine.get(`${file}:${line}`) ?? [], symbol: (id) => symbols.get(id) };
}

/** Function-likes with a body that are not nested in another function: each is analyzed once with its closures. */
function roots(sf: ts.SourceFile): (ts.SignatureDeclaration & { body: ts.Node })[] {
  const out: (ts.SignatureDeclaration & { body: ts.Node })[] = [];
  const visit = (n: ts.Node): void => {
    if (hasBody(n)) {
      out.push(n);
      return;
    }
    ts.forEachChild(n, visit);
  };
  visit(sf);
  return out;
}

/** The innermost symbol whose range holds a line; the module when none does. */
export function symbolAt(symbols: readonly SymbolFact[], line: number): SymbolFact | undefined {
  let best: SymbolFact | undefined;
  for (const s of symbols) {
    if (s.range.startLine > line || s.range.endLine < line) continue;
    if (!best || s.range.endLine - s.range.startLine <= best.range.endLine - best.range.startLine) best = s;
  }
  return best;
}

/**
 * Source-to-sink taint findings: TS/JS through the compiler, Python, Go, Java, Rust, C#, Kotlin, Ruby and PHP through
 * tree-sitter scopes, both
 * inter-procedural over resolved project calls. One finding per rule, sink call and source; the evidence holds the source, the
 * assignments it went through, and the call path from the analyzed function to the sink.
 */
export async function taintFindings(ws: Workspace, store: Store, source: SourceView, config: RulesConfig): Promise<FindingFact[]> {
  if (!config.taintEnabled) return [];
  const cfg = compileTaint(config);
  const hits: TaintHit[] = [];
  const files = store.listFiles();
  let sites: CallSites | undefined;
  for (const wp of ws.projects) {
    const own = files.filter((f) => ws.projectOf(f.path)?.name === wp.name);
    const tsFiles = own.filter((f) => f.language === "typescript" || f.language === "javascript").map((f) => f.path);
    if (tsFiles.length > 0) {
      const project = source.loaded(tsFiles[0]!);
      for (const file of tsFiles) {
        const analyzer = new TsTaintAnalyzer(cfg, project, project.checker(file), hits);
        for (const fn of roots(project.sourceFile(file))) analyzer.analyze(fn, file, [], []);
      }
    }
    const syntax = own.filter((f) => isStatementLanguage(f.language));
    if (syntax.length > 0) {
      const langs = syntax.map((f) => f.language).filter(isStatementLanguage);
      sites ??= callSites(store);
      const analyzer = new SyntaxTaintAnalyzer(cfg, await loadGrammars(langs), sites, (file) => readFileSync(ws.absPath(file), "utf8"), hits);
      try {
        for (const f of syntax) if (isStatementLanguage(f.language)) analyzer.analyzeFile(f.path, f.language);
      } finally {
        analyzer.dispose();
      }
    }
  }
  const symbolsOf = new Map<string, SymbolFact[]>();
  const symbols = (file: string) => {
    let list = symbolsOf.get(file);
    if (!list) symbolsOf.set(file, (list = store.listSymbols(file)));
    return list;
  };
  const byId = new Map<string, FindingFact>();
  for (const h of hits) {
    const rule = cfg.rules.get(h.rule)!;
    const ruleId = `taint:${h.rule}`;
    const location = { file: h.sink.file, startLine: h.sink.startLine, endLine: h.sink.endLine };
    const id = findingId(ruleId, location, [`source:${h.trace.source.at}`]);
    if (byId.has(id)) continue;
    const path = h.frames.map((f) => {
      const s = symbolAt(symbols(f.file), f.fnStart);
      return { target: s ? displayTarget(s.id) : `${f.file}:${f.fnStart}`, at: `${f.file}:${f.at}` };
    });
    const scoped = h.provenance.source === "scope";
    byId.set(id, {
      id,
      ruleId,
      severity: rule.severity,
      message: `${rule.title}: ${h.trace.source.text} (${h.trace.source.at}) reaches ${h.sink.text}`,
      location,
      evidence: {
        rule: h.rule,
        source: h.trace.source,
        steps: h.trace.steps,
        sink: { text: h.sink.text, at: `${h.sink.file}:${h.sink.startLine}` },
        path,
        provenance: { ...h.provenance, ...(scoped ? { detail: SCOPE_TAINT_CAVEAT } : {}) },
        language: languageOf(h.sink.file),
      },
    });
  }
  return [...byId.values()];
}
