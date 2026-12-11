/**
 * Disagreement samples for hand review: bun run bench:sample <work-dir> [per-bucket]
 *
 * Reads <work-dir>/results/normalized.json (written by run.ts) and, per real repo and category, picks up to n
 * findings that exactly one tool reports and up to n that another tool reports but skim does not, with the source
 * line for context. The order is a hash of the location, so reruns pick the same sample. Output:
 * <work-dir>/results/review-candidates.json, to be labelled by hand into bench/results/review.json.
 */
import { createHash } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { inScope, type Finding } from "./normalize.ts";

const TOL = 2;
const CATEGORIES = ["taint", "architecture", "unused"] as const;

const work = Bun.argv[2];
if (work === undefined) {
  console.error("usage: bun run bench:sample <work-dir> [per-bucket]");
  process.exit(2);
}
const perBucket = Number(Bun.argv[3] ?? 15);
const findings: Finding[] = JSON.parse(readFileSync(join(work, "results", "normalized.json"), "utf8"));
const raw = JSON.parse(readFileSync(join(import.meta.dir, "results", "summary.json"), "utf8")) as { repos: Record<string, unknown>; performance: { tool: string; target: string }[] };
/** Analyzers that ran per repo, from the performance records. */
const summary = {
  repos: raw.repos,
  tools: Object.fromEntries(Object.keys(raw.repos).map((r) => [r, [...new Set(raw.performance.filter((p) => p.target === r && p.tool !== "codegraph").map((p) => p.tool))]])) as Record<string, string[]>,
};

const near = (a: Finding, b: Finding) => a.file === b.file && a.rule === b.rule && Math.abs(a.line - b.line) <= TOL;
const rank = (f: Finding) => createHash("sha1").update(`${f.tool}:${f.rule}:${f.file}:${f.line}`).digest("hex");
const lineOf = (repo: string, f: Finding) => {
  const path = join(work, "repos", repo, f.file);
  return existsSync(path) ? (readFileSync(path, "utf8").split("\n")[f.line - 1] ?? "").trim().slice(0, 160) : "";
};

const out: Record<string, unknown>[] = [];
for (const repo of Object.keys(summary.repos)) {
  for (const category of CATEGORIES) {
    const of = findings.filter((f) => f.target === repo && f.category === category);
    const ran = summary.tools[repo] ?? [];
    // a finding can only disagree with tools that ran on the repo and have its rule
    const others = (f: Finding) => ran.filter((t) => t !== f.tool && inScope(t, f.rule));
    const only = of.filter((f) => others(f).length > 0 && !of.some((g) => g.tool !== f.tool && near(f, g)));
    const skimMisses = of.filter((f) => f.tool !== "skim" && ran.includes("skim") && !of.some((g) => g.tool === "skim" && near(f, g)));
    const pick = (xs: Finding[]) => [...xs].sort((a, b) => rank(a).localeCompare(rank(b))).slice(0, perBucket);
    for (const [bucket, xs] of [["only-one-tool", only], ["skim-misses", skimMisses]] as const) {
      for (const f of pick(xs)) out.push({ repo, category, bucket, tool: f.tool, rule: f.rule, at: `${f.file}:${f.line}`, code: lineOf(repo, f), population: xs.length });
    }
  }
}
writeFileSync(join(work, "results", "review-candidates.json"), `${JSON.stringify(out, null, 1)}\n`);
console.log(`${out.length} candidates -> ${join(work, "results", "review-candidates.json")}`);
