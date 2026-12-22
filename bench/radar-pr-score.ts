import { z } from "zod";

/**
 * Validation and metrics of the PR precision protocol (frozen in rx-baseline-rubric.md): F false, V verified
 * structural, M meaningful, D actionable defect, I indeterminate. Everything here is pure and offline.
 */
export const LABELS = ["F", "V", "M", "D", "I"] as const;
export type Label = (typeof LABELS)[number];
export const ROLES = ["baseline", "candidate"] as const;
export type Role = (typeof ROLES)[number];

const sha = z.string().regex(/^[0-9a-f]{40}$/);
const digest = z.string().regex(/^[0-9a-f]{64}$/);
const id = z.string().regex(/^[0-9a-f]{12}$/);
const count = z.number().int().nonnegative();
const text = z.string().trim().min(1);

const labelSchema = z.strictObject({ candidate: id, label: z.enum(LABELS), rationale: text, read: z.array(z.string().regex(/^\S.*:\d+(-\d+)?$/)).min(1) });
export const labelsSchema = z.array(labelSchema);
export type LabelRecord = z.infer<typeof labelSchema>;

const runSchema = z.strictObject({
  /** Adjudicated candidates: the first ten of the PR in Radar order. */
  candidates: z.array(id).max(10),
  unadjudicated: count,
  omissions: z.array(z.string()),
});

const prSchema = z.strictObject({
  repo: z.string().regex(/^[\w.-]+\/[\w.-]+$/),
  number: z.number().int().positive(),
  source: z.enum(["github", "synthetic"]),
  real: z.boolean(),
  base: sha,
  head: sha,
  /** The commits the downloaded archives name themselves; null when they were not checked. */
  verified: z.strictObject({ base: sha, head: sha }).nullable(),
  changedFiles: count,
  /** Changed Go, TS, JS and Python files, tests included. */
  sourceFiles: count,
  runs: z.strictObject({ baseline: runSchema, candidate: runSchema }).nullable(),
  /** Why there are no runs. */
  failure: text.nullable(),
});
export type PrRecord = z.infer<typeof prSchema>;

const candidateSchema = z.strictObject({
  id,
  repo: z.string(),
  number: z.number().int().positive(),
  check: text,
  target: text,
  claims: z.array(text).min(1),
  cited: z.array(z.string().regex(/^(was )?\S.*:\d+$/)),
});

export const recordSchema = z.strictObject({
  protocol: z.strictObject({ rubricSha256: digest, sampleSha256: digest }),
  binaries: z.strictObject({ baseline: z.strictObject({ name: text, sha256: digest }), candidate: z.strictObject({ name: text, sha256: digest }) }),
  prs: z.array(prSchema),
  excluded: z.array(z.strictObject({ repo: z.string(), number: z.number().int().positive(), reason: text })),
  candidates: z.array(candidateSchema),
  labels: z.strictObject({ first: labelsSchema, second: labelsSchema, final: labelsSchema }),
});
export type Record_ = z.infer<typeof recordSchema>;

export interface Pin {
  repo: string;
  number: number;
  base?: string;
  head: string;
  excluded?: string;
}
export interface Sample {
  prs: Pin[];
  excluded: Pin[];
}

const key = (p: { repo: string; number: number }) => p.repo + "#" + p.number;

function unique(what: string, keys: string[]): void {
  const seen = new Set<string>();
  for (const k of keys) {
    if (seen.has(k)) throw new Error("duplicate " + what + " " + k);
    seen.add(k);
  }
}

function sameSet(what: string, got: string[], want: string[]): void {
  unique(what, got);
  const missing = want.filter((k) => !got.includes(k));
  const extra = got.filter((k) => !want.includes(k));
  if (missing.length + extra.length > 0) throw new Error(what + ": missing [" + missing + "], unexpected [" + extra + "]");
}

/** Parses a result record and refuses whatever the protocol does not allow; real records must be the frozen sample. */
export function validate(input: unknown, sample: Sample): Record_ {
  const r = recordSchema.parse(input);
  unique("PR", [...r.prs, ...r.excluded].map(key));
  for (const p of r.prs) {
    const k = key(p);
    if (p.real !== (p.source === "github")) throw new Error(k + ": a " + p.source + " record cannot be marked real=" + p.real);
    if ((p.runs === null) === (p.failure === null)) throw new Error(k + ": exactly one of runs and failure is needed");
    if (p.runs !== null && (p.verified?.base !== p.base || p.verified.head !== p.head)) throw new Error(k + ": base and head sha are not verified");
    if (p.real) {
      const pin = sample.prs.find((s) => key(s) === k);
      if (pin === undefined) throw new Error(k + ": marked real but not in the sample");
      if (pin.base !== p.base || pin.head !== p.head) throw new Error(k + ": sha differs from the sample");
    }
  }
  sameSet("eligible PR", r.prs.filter((p) => p.real).map(key), sample.prs.map(key));
  sameSet("excluded PR", r.excluded.map(key), sample.excluded.map(key));
  const listed = new Set(r.prs.flatMap((p) => ROLES.flatMap((role) => (p.runs?.[role].candidates ?? []).map((c) => key(p) + " " + c))));
  sameSet("candidate", r.candidates.map((c) => key(c) + " " + c.id), [...listed]);
  for (const role of ROLES) for (const p of r.prs) unique(role + " candidate", p.runs?.[role].candidates ?? []);
  const ids = r.candidates.map((c) => c.id);
  unique("candidate id", ids);
  for (const set of ["first", "second", "final"] as const) sameSet(set + " label", r.labels[set].map((l) => l.candidate), ids);
  return r;
}

/** Changed files a run judged: Radar states how many it left out as tests or as not indexed. */
export function judgedFiles(changedFiles: number, omissions: readonly string[]): number {
  let left = changedFiles;
  for (const o of omissions) {
    const skipped = /^(\d+) changed (?:test )?file\(s\) are not (?:indexed|judged)\b/.exec(o);
    if (skipped !== null) left -= Number(skipped[1]);
    else if (!/^\w+: \d+ candidate\(s\), only the first \d+ are listed$/.test(o)) throw new Error("unknown omission: " + o);
  }
  if (left < 0) throw new Error("more files omitted than changed");
  return left;
}

const round = (x: number) => Math.round(x * 1000) / 1000;

export interface Proportion {
  hits: number;
  of: number;
  /** null when nothing can be divided. */
  value: number | null;
  wilson95: [number, number] | null;
}

export function proportion(hits: number, of: number): Proportion {
  if (of === 0) return { hits, of, value: null, wilson95: null };
  const z95 = 1.959963984540054;
  const p = hits / of;
  const d = 1 + z95 ** 2 / of;
  const mid = (p + z95 ** 2 / (2 * of)) / d;
  const half = (z95 * Math.sqrt((p * (1 - p)) / of + z95 ** 2 / (4 * of * of))) / d;
  return { hits, of, value: round(p), wilson95: [round(Math.max(0, mid - half)), round(Math.min(1, mid + half))] };
}

export function precision(labels: readonly Label[]) {
  const counts = Object.fromEntries(LABELS.map((l) => [l, labels.filter((x) => x === l).length])) as Record<Label, number>;
  const useful = counts.M + counts.D;
  const holds = counts.V + useful;
  const decided = holds + counts.F;
  return {
    counts,
    structural: proportion(holds, decided),
    meaningful: proportion(useful, decided),
    worstCase: { structural: proportion(holds, decided + counts.I), meaningful: proportion(useful, decided + counts.I) },
  };
}

/** Raw agreement and Cohen's kappa of two label sets over the same candidates. */
export function agreement(a: readonly LabelRecord[], b: readonly LabelRecord[]) {
  const other = new Map(b.map((l) => [l.candidate, l.label]));
  const pairs = a.map((l): [Label, Label | undefined] => [l.label, other.get(l.candidate)]);
  if (b.length !== a.length || pairs.some(([, y]) => y === undefined)) throw new Error("the label sets cover different candidates");
  const n = pairs.length;
  const same = pairs.filter(([x, y]) => x === y).length;
  if (n === 0) return { n, same, raw: null, kappa: null };
  const chance = LABELS.reduce((s, l) => s + (pairs.filter(([x]) => x === l).length * pairs.filter(([, y]) => y === l).length) / (n * n), 0);
  // both labelers used one and the same label: chance agreement is certain and kappa is undefined
  return { n, same, raw: round(same / n), kappa: chance === 1 ? null : round((same / n - chance) / (1 - chance)) };
}

export function score(r: Record_) {
  const real = r.prs.filter((p) => p.real);
  const analyzed = real.filter((p) => p.runs !== null);
  const sum = (ps: PrRecord[], f: (p: PrRecord) => number) => ps.reduce((s, p) => s + f(p), 0);
  const byRole = (role: Role) => {
    const ids = new Set(analyzed.flatMap((p) => p.runs![role].candidates));
    const labels = (set: LabelRecord[]) => precision(set.filter((l) => ids.has(l.candidate)).map((l) => l.label));
    return {
      adjudicated: ids.size,
      unadjudicated: sum(analyzed, (p) => p.runs![role].unadjudicated),
      judgedFiles: sum(analyzed, (p) => judgedFiles(p.changedFiles, p.runs![role].omissions)),
      zeroCandidatePrs: analyzed.filter((p) => p.runs![role].candidates.length === 0).length,
      claimBeyondInterval: ids.size >= 20,
      first: labels(r.labels.first),
      second: labels(r.labels.second),
      final: labels(r.labels.final),
    };
  };
  return {
    coverage: {
      sampled: real.length + r.excluded.length,
      eligible: real.length,
      analyzed: analyzed.length,
      changedFiles: sum(real, (p) => p.changedFiles),
      changedSourceFiles: sum(real, (p) => p.sourceFiles),
    },
    agreement: agreement(r.labels.first, r.labels.second),
    baseline: byRole("baseline"),
    candidate: byRole("candidate"),
  };
}
