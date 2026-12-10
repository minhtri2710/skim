import { readFileSync } from "node:fs";
import ts from "typescript";
import { languageOf, type Language } from "../lang/registry.ts";
import { loadGrammars } from "../lang/treesitter.ts";
import { findingId, type FindingFact, type SymbolFact } from "../model.ts";
import type { TaintHit } from "../slice/taint-model.ts";
import { SyntaxTaintAnalyzer, type TaintSyntaxLanguage } from "../slice/taint-syntax.ts";
import { hasBody, TsTaintAnalyzer } from "../slice/taint-ts.ts";
import type { SourceView } from "../slice/source.ts";
import { displayTarget } from "../slice/target.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import type { RulesConfig } from "./config.ts";
import { compileTaint } from "./taint-catalog.ts";

const SYNTAX_TAINT: ReadonlySet<Language> = new Set<TaintSyntaxLanguage>(["python", "go", "java"]);

export const SYNTAX_TAINT_CAVEAT = "intra-function syntactic flow only (no types, no calls followed); confidence 0.5";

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
 * Source-to-sink taint findings: TS/JS through the compiler (inter-procedural over project calls), Python, Go and
 * Java intra-function by syntax. One finding per rule, sink call and source; the evidence holds the source, the
 * assignments it went through, and the call path from the analyzed function to the sink.
 */
export async function taintFindings(ws: Workspace, store: Store, source: SourceView, config: RulesConfig): Promise<FindingFact[]> {
  if (!config.taintEnabled) return [];
  const cfg = compileTaint(config);
  const hits: TaintHit[] = [];
  const files = store.listFiles();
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
    const syntax = own.filter((f) => SYNTAX_TAINT.has(f.language));
    if (syntax.length > 0) {
      const grammars = await loadGrammars(syntax.map((f) => f.language as TaintSyntaxLanguage));
      const analyzer = new SyntaxTaintAnalyzer(cfg, grammars, hits);
      for (const f of syntax) analyzer.analyzeFile(f.path, f.language as TaintSyntaxLanguage, readFileSync(ws.absPath(f.path), "utf8"));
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
    const syntaxOnly = h.provenance.source === "syntax";
    byId.set(id, {
      id,
      ruleId,
      severity: rule.severity,
      message: `${rule.title}: ${h.trace.source.text} (${h.trace.source.at}) reaches ${h.sink.text}${syntaxOnly ? ` [${SYNTAX_TAINT_CAVEAT}]` : ""}`,
      location,
      evidence: {
        rule: h.rule,
        source: h.trace.source,
        steps: h.trace.steps,
        sink: { text: h.sink.text, at: `${h.sink.file}:${h.sink.startLine}` },
        path,
        provenance: { ...h.provenance, ...(syntaxOnly ? { detail: SYNTAX_TAINT_CAVEAT } : {}) },
        language: languageOf(h.sink.file),
      },
    });
  }
  return [...byId.values()];
}
