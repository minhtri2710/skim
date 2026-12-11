import ts from "typescript";
import type { EffectFact } from "../model.ts";
import { sortBy } from "../sort.ts";
import type { CallExtractor, FileCalls } from "./calls.ts";
import { matchEffect, type Catalog } from "../lang/catalog.ts";
import { languageOf } from "../lang/registry.ts";
import { classifyCall, tsArg } from "./catalog.ts";
import type { Project } from "./program.ts";
import { rangeOf } from "./symbols.ts";

/** Direct effects of each symbol in a file: its external calls that the sink catalog classifies. */
/** Built-in TS sinks come from the typed catalog; custom rules from .skim-rules.yaml go through the shared matcher. */
export function extractEffects(project: Project, file: string, calls: FileCalls, extractor: CallExtractor, catalog: Catalog): EffectFact[] {
  const sf = project.sourceFile(file);
  const checker = project.checker(file);
  const out = new Map<string, EffectFact>();
  for (const site of calls.calls) {
    for (const target of site.targets) {
      const ext = target.external;
      if (!ext) continue;
      const callee = site.node.expression;
      const match =
        classifyCall({
          call: site.node,
          ext,
          checker,
          externalOf: (expr) => extractor.externalOf(expr, checker),
        }) ??
        matchEffect(catalog, {
          language: languageOf(file)!,
          callee: ext.member,
          receiver: ts.isPropertyAccessExpression(callee) ? callee.expression.getText() : null,
          receiverModule: ext.pkg,
          modules: [ext.pkg],
          args: (site.node.arguments ?? []).map((a) => tsArg(a, checker)),
        });
      if (!match) continue;
      const callSite = rangeOf(sf, site.node.getStart(sf), site.node.end);
      const key = [site.fromId, callSite.startLine, callSite.startCol, match.kind, match.target, match.operation].join("|");
      if (out.has(key)) continue;
      out.set(key, {
        symbolId: site.fromId,
        kind: match.kind,
        target: match.target,
        operation: match.operation,
        idempotent: match.idempotent,
        callSite,
        provenance: {
          // "ast" when the package came from the receiver's import because its declarations are absent
          source: target.source === "ast" ? "ast" : "type",
          file,
          startLine: callSite.startLine,
          endLine: callSite.endLine,
          confidence: target.source === "ast" ? Math.min(match.confidence, target.confidence) : match.confidence,
          detail: `${target.toId} (${ext.declFile})`,
        },
      });
    }
  }
  return sortBy([...out.values()], (e) => [e.symbolId, e.callSite.startLine, e.callSite.startCol, e.kind, e.target, e.operation]);
}
