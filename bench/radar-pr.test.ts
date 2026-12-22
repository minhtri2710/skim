import { expect, test } from "bun:test";
import { type RadarCandidate, location, units } from "./radar-pr.ts";
import { type LabelRecord, type Record_, type Sample, agreement, judgedFiles, precision, proportion, score, validate } from "./radar-pr-score.ts";

const S = (c: string) => c.repeat(40);
const sample: Sample = {
  prs: [
    { repo: "o/a", number: 1, base: S("a"), head: S("b") },
    { repo: "o/a", number: 2, base: S("c"), head: S("d") },
  ],
  excluded: [{ repo: "o/a", number: 3, head: S("e"), excluded: "no source" }],
};
const [X, Y] = ["0123456789ab", "ba9876543210"];
const label = (candidate: string, l: LabelRecord["label"]): LabelRecord => ({ candidate, label: l, rationale: "read it", read: ["a.go:1"] });

function record(): Record_ {
  const run = (candidates: string[]) => ({ candidates, unadjudicated: 0, omissions: [] });
  const pr = (number: number, base: string, head: string, baseline: string[], candidate: string[]) => ({
    repo: "o/a", number, source: "github" as const, real: true, base, head, verified: { base, head }, changedFiles: 3, sourceFiles: 2, runs: { baseline: run(baseline), candidate: run(candidate) }, failure: null,
  });
  const cand = (id: string) => ({ id, repo: "o/a", number: 1, check: "change_shape", target: "a.go:" + id, claims: ["claim"], cited: ["a.go:1"] });
  return {
    protocol: { rubricSha256: "0".repeat(64), sampleSha256: "1".repeat(64) },
    binaries: { baseline: { name: "old", sha256: "2".repeat(64) }, candidate: { name: "new", sha256: "3".repeat(64) } },
    prs: [pr(1, S("a"), S("b"), [X], [X, Y]), pr(2, S("c"), S("d"), [], [])],
    excluded: [{ repo: "o/a", number: 3, reason: "no source" }],
    candidates: [cand(X), cand(Y)],
    labels: { first: [label(X, "M"), label(Y, "F")], second: [label(X, "M"), label(Y, "V")], final: [label(X, "M"), label(Y, "F")] },
  };
}

test("a valid record scores each binary on its own candidates and keeps both label sets", () => {
  const s = score(validate(record(), sample));
  expect(s.coverage).toEqual({ sampled: 3, eligible: 2, analyzed: 2, changedFiles: 6, changedSourceFiles: 4 });
  expect([s.baseline.adjudicated, s.baseline.zeroCandidatePrs, s.baseline.final.structural.value]).toEqual([1, 1, 1]);
  expect([s.candidate.first.structural.value, s.candidate.second.structural.value]).toEqual([0.5, 1]);
  expect(s.candidate.claimBeyondInterval).toBe(false);
});

const refused: [string, RegExp, (r: any) => void][] = [
  ["a malformed record", /number/, (r) => (r.prs[0].number = "1")],
  ["an unknown field", /note/, (r) => (r.prs[0].note = "x")],
  ["a duplicate PR", /duplicate PR o\/a#1/, (r) => r.prs.push(r.prs[0])],
  ["a PR both eligible and excluded", /duplicate PR o\/a#1/, (r) => (r.excluded[0].number = 1)],
  ["a missing label", /final label: missing \[ba9876543210\]/, (r) => r.labels.final.pop()],
  ["a second label for one candidate", /duplicate second label/, (r) => r.labels.second.push(r.labels.second[0])],
  ["a missing rationale", /rationale/, (r) => delete r.labels.first[0].rationale],
  ["a blank rationale", /rationale/, (r) => (r.labels.first[0].rationale = "  ")],
  ["a label outside the set", /label/, (r) => (r.labels.first[0].label = "X")],
  ["an unverified sha", /not verified/, (r) => (r.prs[0].verified = null)],
  ["an archive of another commit", /not verified/, (r) => (r.prs[0].verified.head = S("f"))],
  ["a sha the sample does not pin", /differs from the sample/, (r) => (r.prs[0].base = r.prs[0].verified.base = S("f"))],
  ["a synthetic record marked real", /synthetic record cannot be marked real/, (r) => (r.prs[0].source = "synthetic")],
  ["a real record outside the sample", /not in the sample/, (r) => (r.prs[0].number = 9)],
  ["a dropped eligible PR", /eligible PR: missing \[o\/a#2\]/, (r) => r.prs.pop()],
  ["a candidate no run lists", /candidate: missing \[\], unexpected/, (r) => (r.prs[0].runs.candidate.candidates = [X])],
  ["neither runs nor a failure", /exactly one of/, (r) => (r.prs[1].runs = null)],
];
for (const [name, why, damage] of refused) {
  test("refuses " + name, () => {
    const r = structuredClone(record());
    damage(r);
    expect(() => validate(r, sample)).toThrow(why);
  });
}

test("a synthetic record that says so is accepted but never scored", () => {
  const r = record();
  r.prs.push({ ...structuredClone(r.prs[1]!), number: 7, source: "synthetic", real: false });
  expect(score(validate(r, sample)).coverage.analyzed).toBe(2);
});

test("a PR that could not be fetched lowers coverage, not precision", () => {
  const r = record();
  Object.assign(r.prs[1]!, { runs: null, failure: "blocked", verified: null });
  const s = score(validate(r, sample));
  expect([s.coverage.eligible, s.coverage.analyzed, s.candidate.judgedFiles, s.candidate.adjudicated]).toEqual([2, 1, 3, 2]);
});

test("tests and unindexed files a run skipped are not counted as judged, per binary", () => {
  const r = record();
  r.prs[0]!.runs!.baseline.omissions = ["1 changed file(s) are not indexed (no language facts): only their paths are seen", "1 changed test file(s) are not judged; tests still count as implementations"];
  const s = score(validate(r, sample));
  expect([s.baseline.judgedFiles, s.candidate.judgedFiles]).toEqual([4, 6]);
  expect(judgedFiles(2, ["change_shape: 60 candidate(s), only the first 50 are listed"])).toBe(2);
  expect(() => judgedFiles(2, ["something new"])).toThrow("unknown omission");
});

test("precision without a denominator is null, never 0 or 1", () => {
  const none = precision([]);
  expect([none.structural, none.worstCase.structural]).toEqual([proportion(0, 0), proportion(0, 0)]);
  expect(none.structural.value).toBeNull();
  const open = precision(["I", "I"]);
  expect([open.structural.value, open.structural.wilson95, open.worstCase.structural.value, open.worstCase.structural.of]).toEqual([null, null, 0, 2]);
});

test("precision follows the frozen formulas", () => {
  const p = precision(["F", "V", "V", "M", "D", "I"]);
  expect([p.structural.hits, p.structural.of, p.meaningful.hits, p.worstCase.meaningful.of]).toEqual([4, 5, 2, 6]);
  // Wilson score interval, published values for 8/10 and 0/10
  expect(proportion(8, 10).wilson95).toEqual([0.49, 0.943]);
  expect(proportion(0, 10).wilson95).toEqual([0, 0.278]);
});

test("Cohen's kappa corrects raw agreement for chance", () => {
  const set = (s: string) => [...s].map((l, i) => label(String(i).padStart(12, "0"), l as LabelRecord["label"]));
  // 2x2 table 20/5/10/15: raw 0.7, chance 0.5, kappa 0.4
  expect(agreement(set("V".repeat(25) + "F".repeat(25)), set("V".repeat(20) + "F".repeat(5) + "V".repeat(10) + "F".repeat(15)))).toEqual({ n: 50, same: 35, raw: 0.7, kappa: 0.4 });
  expect(agreement(set("VV"), set("VV"))).toEqual({ n: 2, same: 2, raw: 1, kappa: null });
  expect(agreement([], [])).toEqual({ n: 0, same: 0, raw: null, kappa: null });
  expect(() => agreement(set("VV"), set("V"))).toThrow("different candidates");
});

test("one unit per check and target, in Radar order, and its id covers what is stated", () => {
  const c = (target: string, subject: string): RadarCandidate => ({ check: "k", target, subject, facts: {}, evidence: ["a.go:3 x := f()"], context: [] });
  const u = units("o/a", 1, [c("b", "1"), c("a", "2"), c("b", "3")]);
  expect(u.map((x) => [x.target, x.statements.map((s) => s.subject)])).toEqual([["b", ["1", "3"]], ["a", ["2"]]]);
  expect(units("o/a", 1, [c("a", "2")])[0]!.id).toBe(u[1]!.id);
  expect(units("o/a", 1, [c("a", "other")])[0]!.id).not.toBe(u[1]!.id);
});

test("evidence is reduced to its location", () => {
  expect(location("src/a b.ts:12 const x = y:3 ")).toBe("src/a b.ts:12");
  expect(location("was a.go:7 func f()")).toBe("was a.go:7");
  expect(() => location("no location")).toThrow();
});
