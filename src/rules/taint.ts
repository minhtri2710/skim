import { readFileSync } from "node:fs";
import ts from "typescript";
import { languageOf } from "../lang/registry.ts";
import { GRAMMAR_VERSION, loadGrammars } from "../lang/treesitter.ts";
import { findingId, type EdgeFact, type FileFact, type FindingFact, type SymbolFact } from "../model.ts";
import { isStatementLanguage } from "../slice/syntax-lang.ts";
import type { CompiledTaint, TaintHit } from "../slice/taint-model.ts";
import { SyntaxTaintAnalyzer, type CallSites } from "../slice/taint-syntax.ts";
import { hasBody, sourceLines, TsTaintAnalyzer } from "../slice/taint-ts.ts";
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

/**
 * The top-level functions of TS/JS files that may run a taint source, by index in roots(). Source lines come from
 * each file's syntax (sourceLines); a symbol holding one may run a source, and so (to a fixpoint) does a symbol
 * holding a call or construction the index resolved to such a symbol. A function runs a source when one of those
 * lines lies in it; a function that runs none yields no finding. Only the files the wanted ones reach through calls
 * are parsed, and no compiler program is loaded.
 */
function sourceRoots(ws: Workspace, store: Store, files: readonly FileFact[], wanted: ReadonlySet<string>, cfg: CompiledTaint): Map<string, number[]> {
  const edges = [...store.listEdges("calls"), ...store.listEdges("instantiates")];
  const known = new Set(files.map((f) => f.path));
  const calleeFiles = new Map<string, Set<string>>();
  for (const e of edges) {
    const to = e.toId.slice(0, e.toId.indexOf("#"));
    if (!known.has(to) || to === e.provenance.file) continue;
    const set = calleeFiles.get(e.provenance.file);
    if (set) set.add(to);
    else calleeFiles.set(e.provenance.file, new Set([to]));
  }
  const scope = new Set(wanted);
  const pending = [...wanted];
  while (pending.length > 0) {
    for (const to of calleeFiles.get(pending.pop()!) ?? []) {
      if (scope.has(to)) continue;
      scope.add(to);
      pending.push(to);
    }
  }
  const symbols = new Map<string, SymbolFact[]>();
  for (const s of store.listSymbols()) {
    const list = symbols.get(s.file);
    if (list) list.push(s);
    else symbols.set(s.file, [s]);
  }
  const spans = new Map<string, [number, number][]>();
  const lines = new Map<string, number[]>();
  const reached = new Set<string>();
  const queue: string[] = [];
  const mark = (file: string, line: number): void => {
    const list = lines.get(file);
    if (list) list.push(line);
    else lines.set(file, [line]);
    for (const s of symbols.get(file) ?? []) {
      if (s.range.startLine > line || line > s.range.endLine) continue;
      if (reached.has(s.id)) continue;
      reached.add(s.id);
      queue.push(s.id);
    }
  };
  for (const f of files) {
    if (!scope.has(f.path)) continue;
    const sf = ts.createSourceFile(f.path, readFileSync(ws.absPath(f.path), "utf8"), ts.ScriptTarget.Latest, true);
    if (wanted.has(f.path)) spans.set(f.path, roots(sf).map((fn) => [lineOf(sf, fn.getStart(sf)), lineOf(sf, fn.end)]));
    for (const line of sourceLines(sf, f.path, cfg)) mark(f.path, line);
  }
  const callers = new Map<string, EdgeFact[]>();
  for (const e of edges) {
    if (!scope.has(e.provenance.file)) continue;
    const list = callers.get(e.toId);
    if (list) list.push(e);
    else callers.set(e.toId, [e]);
  }
  while (queue.length > 0) for (const e of callers.get(queue.pop()!) ?? []) mark(e.provenance.file, e.provenance.startLine);
  const out = new Map<string, number[]>();
  for (const [file, list] of spans) {
    const marked = lines.get(file) ?? [];
    out.set(file, list.flatMap(([start, end], i) => (marked.some((l) => start <= l && l <= end) ? [i] : [])));
  }
  return out;
}

function lineOf(sf: ts.SourceFile, offset: number): number {
  return sf.getLineAndCharacterOfPosition(offset).line + 1;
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
 * Source-to-sink taint findings: TS/JS through the compiler, Python, Go, Java, Rust, C#, Kotlin, Ruby, PHP, Swift,
 * Scala, Dart, C and C++ through tree-sitter scopes, both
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
    // a function that cannot run a source yields no finding; a file without any other needs no compiler program
    const candidates = pending.length > 0 ? sourceRoots(ws, store, tsFiles, new Set(pending.map((f) => f.path)), cfg) : new Map<string, number[]>();
    const analyzing: FileFact[] = [];
    for (const f of pending) {
      if (candidates.get(f.path)!.length > 0) analyzing.push(f);
      else cache.set(f.path, f.merkleHash, []);
    }
    if (analyzing.length > 0) {
      const project = source.loaded(analyzing[0]!.path);
      const groups = new Map<number, FileFact[]>();
      for (const f of analyzing) {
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
          const all = roots(project.sourceFile(f.path));
          for (const i of candidates.get(f.path)!) analyzer.analyze(all[i]!, f.path, [], []);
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
