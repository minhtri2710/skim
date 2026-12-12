import { readFileSync } from "node:fs";
import ts from "typescript";
import { languageOf } from "../lang/registry.ts";
import { GRAMMAR_VERSION, loadGrammars } from "../lang/treesitter.ts";
import { findingId, type EdgeFact, type FileFact, type FindingFact, type SymbolFact } from "../model.ts";
import { isStatementLanguage } from "../slice/syntax-lang.ts";
import type { CompiledTaint, TaintHit } from "../slice/taint-model.ts";
import { SyntaxTaintAnalyzer, type CallSites } from "../slice/taint-syntax.ts";
import { hasBody, TsTaintAnalyzer } from "../slice/taint-ts.ts";
import type { SourceView } from "../slice/source.ts";
import { displayTarget } from "../slice/target.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import type { RulesConfig } from "./config.ts";
import { compileTaint } from "./taint-catalog.ts";
import { CheckCache, type PhaseFindings } from "./cache.ts";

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
 *
 * Each file's functions are analyzed apart (a fresh analyzer, so no file's results depend on another's), and the
 * findings of a file are cached under its Merkle hash: they depend on the callees it imports. A file whose results
 * are cached loads neither its compiler program nor a grammar.
 */
export async function taintFindings(ws: Workspace, store: Store, source: SourceView, config: RulesConfig): Promise<PhaseFindings> {
  if (!config.taintEnabled) return { findings: [], analyzed: [] };
  const cfg = compileTaint(config);
  const cache = new CheckCache<FindingFact>(store, "taint", [config.taint, ts.version, GRAMMAR_VERSION]);
  const perFile: FindingFact[][] = [];
  const files = store.listFiles();
  let sites: CallSites | undefined;
  const symbolsOf = new Map<string, SymbolFact[]>();
  const symbols = (file: string) => {
    let list = symbolsOf.get(file);
    if (!list) symbolsOf.set(file, (list = store.listSymbols(file)));
    return list;
  };
  for (const wp of ws.projects) {
    const own = files.filter((f) => ws.projectOf(f.path)?.name === wp.name);
    const tsFiles = own.filter((f) => f.language === "typescript" || f.language === "javascript");
    // one result list per file, TS/JS first, filled in any order: the merged findings keep this order
    const slots = new Map<string, FindingFact[]>();
    for (const f of [...tsFiles, ...own.filter((o) => isStatementLanguage(o.language))]) {
      const list: FindingFact[] = [];
      perFile.push(list);
      slots.set(f.path, list);
    }
    // TS/JS one tsconfig program at a time, each released when its files are done
    const pending: FileFact[] = [];
    for (const f of tsFiles) {
      const cached = cache.get(f.path, f.merkleHash);
      if (cached) slots.get(f.path)!.push(...cached);
      else pending.push(f);
    }
    if (pending.length > 0) {
      const project = source.loaded(pending[0]!.path);
      const groups = new Map<number, FileFact[]>();
      for (const f of pending) {
        const i = project.programIndex(f.path);
        const g = groups.get(i);
        if (g) g.push(f);
        else groups.set(i, [f]);
      }
      for (const i of [...groups.keys()].sort((a, b) => a - b)) {
        const group = groups.get(i)!;
        for (const f of group) {
          const hits: TaintHit[] = [];
          const analyzer = new TsTaintAnalyzer(cfg, project, project.checker(f.path), hits);
          for (const fn of roots(project.sourceFile(f.path))) analyzer.analyze(fn, f.path, [], []);
          const found = toFindings(hits, cfg, symbols);
          cache.set(f.path, f.merkleHash, found);
          slots.get(f.path)!.push(...found);
        }
        project.releaseProgram(group[0]!.path);
      }
    }
    let analyzer: SyntaxTaintAnalyzer | undefined;
    try {
      for (const f of own) {
        if (!isStatementLanguage(f.language)) continue;
        const cached = cache.get(f.path, f.merkleHash);
        if (cached) {
          slots.get(f.path)!.push(...cached);
          continue;
        }
        if (!analyzer) {
          const langs = own.map((o) => o.language).filter(isStatementLanguage);
          sites ??= callSites(store);
          analyzer = new SyntaxTaintAnalyzer(cfg, await loadGrammars(langs), sites, (file) => readFileSync(ws.absPath(file), "utf8"));
        }
        const found = toFindings(analyzer.analyzeFile(f.path, f.language), cfg, symbols);
        cache.set(f.path, f.merkleHash, found);
        slots.get(f.path)!.push(...found);
      }
    } finally {
      analyzer?.dispose();
    }
  }
  cache.save();
  // a sink reached from several files is reported once, with the first file's trace
  const byId = new Map<string, FindingFact>();
  for (const list of perFile) for (const f of list) if (!byId.has(f.id)) byId.set(f.id, f);
  return { findings: [...byId.values()], analyzed: cache.analyzed };
}

/** Findings of hits in order; a finding id seen before keeps its first trace. */
function toFindings(hits: readonly TaintHit[], cfg: CompiledTaint, symbols: (file: string) => SymbolFact[]): FindingFact[] {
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
