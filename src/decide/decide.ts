import { sha256, type FindingFact, type VerdictFact, type VerdictValue } from "../model.ts";
import type { EnabledDecisionConfig } from "../rules/config.ts";
import { RULES, ruleFamily } from "../rules/rule.ts";
import type { SourceView } from "../slice/source.ts";
import { resolveTarget, TargetError } from "../slice/target.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import { askSystemOne, DecisionError, type SystemOneRequest } from "./systemone.ts";

/** About 4 characters per token: keeps the state near 6000 tokens. */
const STATE_CHAR_BUDGET = 24_000;
const MAX_SNIPPET_LINES = 60;

const QUESTION = "Is this finding a real problem in this code, rather than a false positive of the static analyzer? Judge only from the evidence.";

interface PathStep {
  target: string;
  at: string;
}

interface Evidence {
  path?: PathStep[];
  conditions?: { kind: string; at: string; text: string }[];
  slices?: { at: string; lines: { startLine: number; reason: string; text: string }[] }[];
  import?: { from: string; to: string; line: number };
  imports?: { from: string; to: string; line: number }[];
}

interface DecisionRequest {
  questions: SystemOneRequest["questions"];
  state: string;
  /** sha256 of state, questions and model: equal hashes mean an identical request. */
  inputHash: string;
}

function snippetOf(store: Store, ws: Workspace, source: SourceView, target: string): string | null {
  try {
    const { symbol } = resolveTarget(store, ws, target);
    const end = Math.min(symbol.range.endLine, symbol.range.startLine + MAX_SNIPPET_LINES - 1);
    const more = symbol.range.endLine > end ? `\n... ${symbol.range.endLine - end} lines omitted` : "";
    return `${source.snippet(symbol.file, symbol.range.startLine, end)}${more}`;
  } catch (err) {
    if (err instanceof TargetError) return null;
    throw err;
  }
}

function sections(f: FindingFact, store: Store, ws: Workspace, source: SourceView): string[] {
  const e = f.evidence as Evidence;
  const out: string[] = [];
  for (const s of e.slices ?? []) {
    out.push(`Statement slice of the call at ${s.at} (reason: line):\n${s.lines.map((l) => `${l.startLine} [${l.reason}] ${l.text}`).join("\n")}`);
  }
  if (e.conditions && e.conditions.length > 0) out.push(`Conditions on the path:\n${e.conditions.map((c) => `${c.at} [${c.kind}] ${c.text}`).join("\n")}`);
  for (const step of e.path ?? []) {
    const code = snippetOf(store, ws, source, step.target);
    if (code) out.push(`Source of ${step.target} (call at ${step.at}):\n${code}`);
  }
  for (const imp of [...(e.import ? [e.import] : []), ...(e.imports ?? [])]) {
    out.push(`Import in ${imp.from} line ${imp.line} (to ${imp.to}):\n${source.snippet(imp.from, imp.line, imp.line)}`);
  }
  out.push(`Structured evidence:\n${JSON.stringify(f.evidence)}`);
  return out;
}

/** Deterministic request for a finding; the state is capped at the character budget (later sections are dropped first). */
function buildRequest(f: FindingFact, store: Store, ws: Workspace, source: SourceView, model: string): DecisionRequest {
  const family = RULES[ruleFamily(f.ruleId)];
  let state = [`Rule: ${f.ruleId}`, `Finding: ${f.message}`, `Location: ${f.location.file}:${f.location.startLine}`, "Evidence:"].join("\n");
  let dropped = 0;
  for (const section of sections(f, store, ws, source)) {
    if (state.length + section.length + 2 > STATE_CHAR_BUDGET) {
      dropped++;
      continue;
    }
    state += `\n\n${section}`;
  }
  if (dropped > 0) state += `\n\n[${dropped} evidence section(s) omitted to fit the state budget]`;
  const questions = { real: { type: "noul" as const, instructions: `${family.title}\n${family.description}\n${QUESTION}` } };
  return { questions, state, inputHash: sha256(JSON.stringify({ state, questions }) + model) };
}

function verdictOf(probability: number, config: EnabledDecisionConfig): VerdictValue {
  if (probability >= config.confirmAbove) return "confirmed";
  if (probability <= config.rejectBelow) return "rejected";
  return "uncertain";
}

/**
 * Asks the decision model about every finding without a cached verdict for its current request, with bounded
 * concurrency, and stores the verdicts. Throws when any request fails; verdicts stored before the failure stay.
 */
export async function decideFindings(
  findings: readonly FindingFact[],
  store: Store,
  ws: Workspace,
  source: SourceView,
  config: EnabledDecisionConfig,
): Promise<void> {
  const client = { endpoint: config.endpoint, timeoutMs: config.timeoutMs, apiKey: process.env.SKIM_DECISION_API_KEY?.trim() || undefined };
  const todo: { finding: FindingFact; request: DecisionRequest }[] = [];
  for (const finding of findings) {
    const request = buildRequest(finding, store, ws, source, config.model);
    const cached = store.getVerdict(finding.id);
    if (cached?.inputHash !== request.inputHash) todo.push({ finding, request });
    else if (cached.verdict !== verdictOf(cached.probability, config)) {
      // the thresholds changed since the answer was stored: re-map it without asking again
      store.upsertVerdict({ ...cached, verdict: verdictOf(cached.probability, config) });
    }
  }
  const errors: string[] = [];
  let next = 0;
  const worker = async () => {
    while (next < todo.length && errors.length === 0) {
      const { finding, request } = todo[next++]!;
      try {
        const probability = await askSystemOne(client, { model: config.model, state: request.state, questions: request.questions });
        store.upsertVerdict({
          findingId: finding.id,
          inputHash: request.inputHash,
          model: config.model,
          verdict: verdictOf(probability, config),
          probability,
        });
      } catch (err) {
        errors.push(err instanceof Error ? err.message : String(err));
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(config.concurrency, todo.length) }, worker));
  if (errors.length > 0) throw new DecisionError(errors[0]!);
}

export type VerdictState = (VerdictFact & { stale: boolean; provenance: { source: "decision"; confidence: number; detail: string } }) | null;

/** The stored verdict of a finding, marked stale when the finding's current request differs from the one answered. */
export function currentVerdict(f: FindingFact, store: Store, ws: Workspace, source: SourceView): VerdictState {
  const v = store.getVerdict(f.id);
  if (!v) return null;
  const stale = buildRequest(f, store, ws, source, v.model).inputHash !== v.inputHash;
  return { ...v, stale, provenance: { source: "decision", confidence: Math.max(v.probability, 1 - v.probability), detail: v.model } };
}
