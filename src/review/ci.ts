import { appendFileSync, mkdirSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { blast, check, resolveBase, type Session } from "../ops.ts";
import { renderMarkdown } from "../output/markdown.ts";
import type { Packet } from "../output/packet.ts";
import { toSarif } from "../rules/sarif.ts";
import { changeExitCode } from "./review.ts";

export interface CiResult {
  blast: Awaited<ReturnType<typeof blast>>;
  check: Awaited<ReturnType<typeof check>>;
  /** max(blast exit code, 1 when a new error finding exists). */
  code: number;
  markdown: string;
}

/**
 * One CI gate: blast radius of the change against base, and the findings the change introduces (check
 * --new-since base). Writes SARIF of the new findings to sarifPath and appends the markdown summary to
 * summaryPath (GitHub's $GITHUB_STEP_SUMMARY) when given.
 */
export async function ci(session: Session, opts: { base?: string; sarifPath?: string; summaryPath?: string; version: string }): Promise<CiResult> {
  const base = resolveBase(session, opts.base);
  const b = await blast(session, base, undefined);
  const c = await check(session, { hideRejected: false, newSince: base });
  const findings = c.data.findings;
  const code = changeExitCode(b.data.classification, findings);
  const markdown = [`## skim: ${b.data.classification}, ${findings.length} new finding${findings.length === 1 ? "" : "s"}`, "", renderMarkdown(b as Packet), renderMarkdown(c as Packet)].join("\n");
  if (opts.sarifPath !== undefined) {
    const verdicts = new Map(findings.flatMap((f) => (f.verdict ? [[f.id, f.verdict] as const] : [])));
    mkdirSync(dirname(opts.sarifPath), { recursive: true });
    writeFileSync(opts.sarifPath, `${JSON.stringify(toSarif(findings, verdicts, opts.version), null, 2)}\n`);
  }
  if (opts.summaryPath !== undefined) appendFileSync(opts.summaryPath, `${markdown}\n`);
  return { blast: b, check: c, code, markdown };
}
