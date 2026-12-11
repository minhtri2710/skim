import type { Expected } from "./expected.ts";
import type { Finding, GraphHit } from "./normalize.ts";

type ExpectedFinding = Expected["findings"][number];
type ExpectedEdge = Expected["callEdges"][number];

export interface Tally {
  tp: number;
  fp: number;
  fn: number;
  tn: number;
  precision: number | null;
  recall: number | null;
  f1: number | null;
}

const ratio = (a: number, b: number) => (b === 0 ? null : Math.round((a / b) * 1000) / 1000);

function tally(tp: number, fp: number, fn: number, tn = 0): Tally {
  const precision = ratio(tp, tp + fp);
  const recall = ratio(tp, tp + fn);
  const f1 = precision === null || recall === null || precision + recall === 0 ? null : Math.round(((2 * precision * recall) / (precision + recall)) * 1000) / 1000;
  return { tp, fp, fn, tn, precision, recall, f1 };
}

type Outcome = "TP" | "FN" | "FP" | "TN" | "optional";

export interface FindingScore {
  /** Every expected entry of the category, whether or not the tool has a rule for it. */
  all: Tally;
  /** Only the expected entries (and reported findings) of rules the tool has. */
  inScope: Tally;
  outcomes: { id: string; rule: string; language: string; outcome: Outcome; inScope: boolean }[];
  /** Reported findings of the category's rule families that match no expected entry: false positives. */
  unlisted: Finding[];
}

const lastSegment = (name: string) => name.slice(Math.max(name.lastIndexOf("."), name.lastIndexOf(":")) + 1);

/**
 * Scores one tool on one category. Each reported finding (file relative to the corpus root) is assigned to the
 * nearest expected entry of the same rule within the tolerance, counting alsoAccept locations; a positive with an
 * assigned finding is a TP, without one an FN; a negative with one is an FP. Findings assigned to nothing are FPs.
 * Optional entries absorb their findings and count neither way.
 */
export function scoreFindings(expected: Expected, category: string, findings: readonly Finding[], scope: ReadonlySet<string> | null): FindingScore {
  const tol = expected.lineTolerance;
  const entries = expected.findings.filter((e) => e.category === category);
  const families = new Set<string>(entries.map((e) => e.rule));
  const candidates = findings.filter((f) => f.category === category && families.has(f.rule));
  const distance = (f: Finding, e: ExpectedFinding) => {
    if (f.rule !== e.rule) return Infinity;
    const d = [{ file: e.file, line: e.line }, ...(e.alsoAccept ?? [])].filter((l) => l.file === f.file).map((l) => Math.abs(l.line - f.line));
    const best = Math.min(Infinity, ...d);
    return best <= tol ? best : Infinity;
  };
  const assigned = new Map<ExpectedFinding, number>();
  const unlisted: Finding[] = [];
  for (const f of candidates) {
    let best: ExpectedFinding | null = null;
    let bestD = Infinity;
    for (const e of entries) {
      const d = distance(f, e);
      if (d < bestD || (d === bestD && d !== Infinity && best !== null && !best.shouldFlag && e.shouldFlag)) {
        best = e;
        bestD = d;
      }
    }
    if (best === null) unlisted.push(f);
    else assigned.set(best, (assigned.get(best) ?? 0) + 1);
  }
  const inScope = (rule: string) => scope === null || scope.has(rule);
  const outcomes = entries.map((e) => {
    const hit = assigned.has(e);
    const outcome: Outcome = e.optional ? "optional" : e.shouldFlag ? (hit ? "TP" : "FN") : hit ? "FP" : "TN";
    return { id: e.id, rule: e.rule, language: e.language, outcome, inScope: inScope(e.rule) };
  });
  const count = (os: typeof outcomes, o: Outcome) => os.filter((x) => x.outcome === o).length;
  const scoped = outcomes.filter((o) => o.inScope);
  const unlistedScoped = unlisted.filter((f) => inScope(f.rule)).length;
  return {
    all: tally(count(outcomes, "TP"), count(outcomes, "FP") + unlisted.length, count(outcomes, "FN"), count(outcomes, "TN")),
    inScope: tally(count(scoped, "TP"), count(scoped, "FP") + unlistedScoped, count(scoped, "FN"), count(scoped, "TN")),
    outcomes,
    unlisted,
  };
}

/** Tool answers for one edge, in both directions; null when the tool was not asked (or failed). */
interface EdgeAnswer {
  callees: GraphHit[] | null;
  callers: GraphHit[] | null;
}

export interface EdgeScore {
  id: string;
  language: string;
  kind: string;
  expected: boolean;
  callees: Outcome | null;
  callers: Outcome | null;
}

/**
 * An edge caller -> callee is present in the callees answer when it lists the callee's definition (same file, line
 * within the tolerance, same last name segment), and in the callers answer when it lists a call site in the caller's
 * file whose enclosing function has the caller's name or whose line is the expected call line.
 */
export function scoreEdge(edge: ExpectedEdge, answer: EdgeAnswer, tol: number, rel: (corpusFile: string) => string): EdgeScore {
  const calleeFile = rel(edge.callee.file);
  const callerFile = rel(edge.caller.file);
  const outcome = (present: boolean): Outcome => (edge.expected ? (present ? "TP" : "FN") : present ? "FP" : "TN");
  const inCallees =
    answer.callees === null
      ? null
      : answer.callees.some((h) => h.file === calleeFile && Math.abs(h.line - edge.callee.line) <= tol && lastSegment(h.name) === lastSegment(edge.callee.name));
  const inCallers =
    answer.callers === null
      ? null
      : answer.callers.some((h) => h.file === callerFile && (lastSegment(h.name) === lastSegment(edge.caller.name) || (edge.callLine !== null && h.line === edge.callLine)));
  return {
    id: edge.id,
    language: edge.language,
    kind: edge.kind,
    expected: edge.expected,
    callees: inCallees === null ? null : outcome(inCallees),
    callers: inCallers === null ? null : outcome(inCallers),
  };
}

export function tallyOutcomes(outcomes: readonly (Outcome | null)[]): Tally | null {
  const os = outcomes.filter((o): o is Outcome => o !== null);
  if (os.length === 0) return null;
  const n = (o: Outcome) => os.filter((x) => x === o).length;
  return tally(n("TP"), n("FP"), n("FN"), n("TN"));
}

// ------------------------------------------------------------------ agreement on real repos

interface Located {
  file: string;
  line: number;
}

/** Size of a one-to-one matching of a and b: same file, lines within tol, greedy by line distance. */
function matched(a: readonly Located[], b: readonly Located[], tol: number): number {
  const byFile = new Map<string, number[]>();
  for (const x of b) byFile.set(x.file, [...(byFile.get(x.file) ?? []), x.line]);
  let n = 0;
  for (const x of a) {
    const lines = byFile.get(x.file);
    if (!lines) continue;
    let best = -1;
    for (let i = 0; i < lines.length; i++) if (Math.abs(lines[i]! - x.line) <= tol && (best < 0 || Math.abs(lines[i]! - x.line) < Math.abs(lines[best]! - x.line))) best = i;
    if (best >= 0) {
      lines.splice(best, 1);
      n++;
    }
  }
  return n;
}

/** Jaccard index of two location sets with a line tolerance; null when both are empty. */
export function jaccard(a: readonly Located[], b: readonly Located[], tol: number): { both: number; onlyA: number; onlyB: number; jaccard: number | null } {
  const dedupe = (xs: readonly Located[]) => [...new Map(xs.map((x) => [`${x.file}:${x.line}`, x])).values()];
  const ua = dedupe(a);
  const ub = dedupe(b);
  const both = matched(ua, ub, tol);
  const union = ua.length + ub.length - both;
  return { both, onlyA: ua.length - both, onlyB: ub.length - both, jaccard: union === 0 ? null : Math.round((both / union) * 1000) / 1000 };
}

// ------------------------------------------------------------------ OWASP Benchmark

export interface OwaspRow {
  cwe: number;
  category: string;
  tp: number;
  fn: number;
  fp: number;
  tn: number;
  tpr: number | null;
  fpr: number | null;
  /** The Benchmark's score: TPR - FPR (Youden index). */
  score: number | null;
}

interface OwaspCase {
  test: string;
  category: string;
  real: boolean;
  cwe: number;
}

/** Parses expectedresults-*.csv: "# test name, category, real vulnerability, cwe, ..." then one line per test. */
export function parseOwaspExpected(csv: string): OwaspCase[] {
  return csv
    .split("\n")
    .filter((l) => l.trim() !== "" && !l.startsWith("#"))
    .map((l) => {
      const [test, category, real, cwe] = l.split(",").map((s) => s.trim());
      return { test: test!, category: category!, real: real === "true", cwe: Number(cwe) };
    });
}

/**
 * Official Benchmark scoring per CWE: a test case is reported when the tool has a finding of that CWE in the test's
 * file; TP/FN over the real vulnerabilities, FP/TN over the fake ones.
 */
export function owaspScore(cases: readonly OwaspCase[], reported: ReadonlyMap<string, ReadonlySet<number>>, cwes: readonly number[]): OwaspRow[] {
  return cwes.map((cwe) => {
    const of = cases.filter((c) => c.cwe === cwe);
    const flagged = (c: OwaspCase) => reported.get(c.test)?.has(cwe) ?? false;
    const tp = of.filter((c) => c.real && flagged(c)).length;
    const fn = of.filter((c) => c.real && !flagged(c)).length;
    const fp = of.filter((c) => !c.real && flagged(c)).length;
    const tn = of.filter((c) => !c.real && !flagged(c)).length;
    const tpr = ratio(tp, tp + fn);
    const fpr = ratio(fp, fp + tn);
    return { cwe, category: of[0]?.category ?? "?", tp, fn, fp, tn, tpr, fpr, score: tpr === null || fpr === null ? null : Math.round((tpr - fpr) * 1000) / 1000 };
  });
}
