import { EXIT_CODES } from "../blast/blast.ts";
import { untrackedFiles, pathMap, revParse, type Revision } from "../blast/git.ts";
import type { FindingFact } from "../model.ts";
import { outline } from "../nav/outline.ts";
import { BASE_CAVEAT, blastNext, blastSections, resolveBase, shortRev, signatureLines, type Session } from "../ops.ts";
import { STATIC_CAVEAT, type Packet, type Section } from "../output/packet.ts";
import { lineTarget, TargetError } from "../slice/target.ts";
import { analyzeChange, type Change } from "./change.ts";

/** worktree: staged and unstaged changes and untracked files against HEAD; staged: the git index against HEAD; branch: the working tree against the merge-base. */
export type ReviewMode = "worktree" | "staged" | "branch";

export interface ReviewData {
  mode: ReviewMode;
  base: string;
  head: string;
  classification: Change["report"]["classification"];
  changedFiles: string[];
  untracked: { file: string; outline: string[] }[];
  symbols: Change["report"]["symbols"];
  findings: { introduced: FindingFact[]; resolved: FindingFact[]; moved: number };
}

const UNTRACKED_OUTLINE_LINES = 30;

function findingLine(f: FindingFact): string {
  return `${f.severity} ${f.ruleId} ${lineTarget(f.location.file, f.location.startLine)}: ${f.message}`;
}

/** One evidence packet for a change under review: what changed, how far it reaches, and which findings it adds or removes. */
export async function review(session: Session, mode: ReviewMode): Promise<Packet<ReviewData>> {
  const base = mode === "branch" ? resolveBase(session, undefined) : revParse(session.root, "HEAD");
  const head: Revision = mode === "staged" ? { kind: "staged" } : { kind: "worktree" };
  const change = await analyzeChange(session, base, head, true);
  const { report, findings } = change;
  const untracked = head.kind === "worktree" ? untrackedFiles(change.repo, pathMap(session.workspace, change.repo)) : [];
  const outlines = untracked.map((file) => {
    try {
      const p = outline(session, file);
      return { file, outline: p.sections.flatMap((s) => s.lines).slice(0, UNTRACKED_OUTLINE_LINES) };
    } catch (err) {
      if (err instanceof TargetError) return { file, outline: [err.message] };
      throw err;
    }
  });
  const sections: Section[] = [
    {
      title: "Summary",
      priority: 5,
      lines: [
        `${report.classification}: ${report.changedFiles.length} source files, ${report.symbols.length} symbols changed, ${report.entryPoints.length} entry points changed`,
        `findings: ${findings.introduced.length} introduced, ${findings.resolved.length} resolved${findings.moved > 0 ? `, ${findings.moved} moved with the code` : ""}`,
        ...(untracked.length > 0 ? [`untracked: ${untracked.length} files`] : []),
      ],
    },
    ...(findings.introduced.length > 0 ? [{ title: `Introduced findings (${findings.introduced.length})`, priority: 4, lines: findings.introduced.map(findingLine) }] : []),
    ...(findings.resolved.length > 0 ? [{ title: `Resolved findings (${findings.resolved.length})`, priority: 1, lines: findings.resolved.map(findingLine) }] : []),
    {
      title: `Changed symbols (${report.symbols.length})`,
      priority: 3,
      lines:
        report.symbols.length > 0
          ? report.symbols.flatMap((c) => [`${c.classification} ${c.change} ${c.target} [${c.kind}${c.exported ? ", exported" : ""}] ${c.lines}`, ...signatureLines(c.signature, true).map((l) => `  ${l}`)])
          : ["no symbol changed"],
    },
    ...outlines.map((o) => ({ title: `Untracked ${o.file}`, priority: 2, lines: o.outline })),
    ...blastSections(report).slice(1),
  ];
  return {
    title: `review of ${mode === "staged" ? "staged changes" : mode === "branch" ? "the branch" : "the working tree"} against ${shortRev(base)}: ${report.classification}`,
    sections,
    evidence: [{ source: "git", confidence: 1 }, { source: "rule", confidence: 1 }, { source: "ast", confidence: 1 }],
    caveats: [STATIC_CAVEAT, BASE_CAVEAT],
    next: [
      ...findings.introduced.slice(0, 2).map((f) => ({ tool: "context" as const, args: { target: lineTarget(f.location.file, f.location.startLine) } })),
      ...blastNext(report),
    ],
    data: {
      mode,
      base,
      head: report.head,
      classification: report.classification,
      changedFiles: report.changedFiles,
      untracked: outlines,
      symbols: report.symbols,
      findings,
    },
  };
}

/** Exit code of a review or ci run: the blast code, raised to 1 when the change introduces an error finding. */
export function changeExitCode(classification: ReviewData["classification"], introduced: readonly FindingFact[]): number {
  return Math.max(EXIT_CODES[classification], introduced.some((f) => f.severity === "error") ? 1 : 0);
}
