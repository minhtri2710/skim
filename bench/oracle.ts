/**
 * Oracle of the agent benchmark (g-agent-bench): the task contract, its grounding in the fixture sources, a parser of
 * skim's text output into sections, items and cited source lines, and the judgment of one final answer.
 * The scripted agent never sees an expectation: agent.ts passes only intent, first invocation and choose to it, and
 * judges the final answer after the episode ends.
 */
import { existsSync, lstatSync, readFileSync, readdirSync } from "node:fs";
import { join, normalize, relative, resolve } from "node:path";
import { z } from "zod";

const relPath = z
  .string()
  .min(1)
  .refine((p) => !p.startsWith("/") && !normalize(p).startsWith("..") && !p.includes("\\"), "a path inside the fixture");
/** <relpath>:<qualified name, line or range>, as skim prints it. */
const target = z.string().regex(/^[^\s:]+:\S+$/);
const line = z.int().min(1);

const invocation = z.union([z.array(z.string().min(1)).min(1), z.object({ tool: z.string().min(1), args: z.record(z.string(), z.unknown()) }).strict()]);

/** A worktree of the task's repository, created from its commit; "main" is the copy itself. */
const rootName = z.string().regex(/^[a-z][a-z0-9-]*$/);

/** A source line that shows why a claim is true (or, on a forbidden claim, false); checked against the fixture at load. */
const ground = z.object({ file: relPath, line, col: line.optional(), text: z.string().min(1) }).strict();

/**
 * One item of the output: a line in a section. section: the heading without its count ("Callers" for "## Callers (3)",
 * "" for the lines before the first heading); target: the item's first target, exactly; at/col: its location
 * ("at line 6", "at f:5", a leading "8:20"); span: its "lines a-b"; words: tokens the item has, in order.
 */
const itemClaim = z
  .object({
    section: z.string().optional(),
    target: target.optional(),
    at: line.optional(),
    col: line.optional(),
    span: z.tuple([line, line]).optional(),
    words: z.array(z.string().min(1)).optional(),
    /** Counterevidence: the claim says something is absent or does not happen (no caller, no path, no effect). */
    counter: z.literal(true).optional(),
    ground: z.array(ground).min(1),
  })
  .strict()
  .refine((c) => c.target !== undefined || (c.words?.length ?? 0) > 0, "a claim names a target or words");
/** Every line from..to of file is cited (printed as source) somewhere in the answer. */
const citeClaim = z.object({ cites: z.object({ file: relPath, from: line, to: line }).strict(), counter: z.literal(true).optional() }).strict();
const claim = z.union([citeClaim, itemClaim]);

const answer = z
  .object({
    /** The targets of the "# " header line, exactly and in order. */
    subject: z.array(target).optional(),
    require: z.array(claim).min(1),
    forbid: z.array(itemClaim).default([]),
    /** Sections whose every item must be a required claim: anything else there is a false or irrelevant claim. */
    closed: z.array(z.string()).default([]),
  })
  .strict();
const error = z
  .object({
    /** The error names this input (the unknown name, or the file that is gone). */
    quotes: z.string().min(1),
    /** Targets the error must list (an ambiguity names its candidates). */
    candidates: z.array(target).default([]),
  })
  .strict();
const expectation = z.union([z.object({ answer }).strict(), z.object({ error }).strict()]);

const ask = z
  .object({
    intent: z.string().min(1),
    first: invocation,
    choose: z.string().min(1).optional(),
    /** What the binary must offer: a CLI command word, an MCP tool, or tool:mode. */
    capability: z.string().regex(/^[a-z_]+(:[a-z-]+)?$/),
    /** The worktree the ask runs in; default main. */
    in: rootName.optional(),
    expect: expectation,
  })
  .strict();
const edit = z.union([
  z.object({ path: relPath, write: z.string() }).strict(),
  z.object({ path: relPath, delete: z.literal(true) }).strict(),
  z.object({ path: relPath, renameTo: relPath }).strict(),
]);
const turn = z.union([ask, z.object({ edit: z.array(edit).min(1), in: rootName.optional() }).strict(), z.object({ worktree: rootName }).strict()]);

/** What a task exercises; coverage is reported per tag. */
export const TAGS = [
  "exact",
  "ambiguous",
  "recovery",
  "natural-language",
  "no-lexical-overlap",
  "long-context",
  "budget",
  "slice",
  "dataflow",
  "multi-step",
  "edit",
  "delete",
  "rename",
  "counterevidence",
  "multilingual",
  "worktree",
  "error",
  "cross-service",
] as const;

const task = z
  .object({
    id: z.string().regex(/^[a-z0-9-]+$/),
    tags: z.array(z.enum(TAGS)).min(1),
    /** The 19 tasks of the friction benchmark the product was built against; reported as their own cohort. */
    cohort: z.literal("original").optional(),
    /** Scenario family; a family is wholly in one split. */
    family: z.string().regex(/^[a-z0-9-]+$/),
    split: z.enum(["tuning", "holdout"]),
    /** The repository the task runs on, relative to bench/agent. */
    fixture: z.string().min(1),
    surface: z.enum(["cli", "mcp"]),
    turns: z.array(turn).min(1),
  })
  .strict()
  .superRefine((t, ctx) => {
    const asks = t.turns.filter((x): x is Ask => "intent" in x);
    if (asks.length === 0) ctx.addIssue({ code: "custom", message: t.id + ": no ask" });
    const roots = new Set(["main"]);
    for (const x of t.turns) {
      if ("worktree" in x) {
        if (roots.has(x.worktree)) ctx.addIssue({ code: "custom", message: t.id + ": worktree " + x.worktree + " exists" });
        roots.add(x.worktree);
      } else if (x.in !== undefined && !roots.has(x.in)) ctx.addIssue({ code: "custom", message: t.id + ": no worktree " + x.in + " yet" });
    }
    for (const a of asks)
      if (Array.isArray(a.first) !== (t.surface === "cli")) ctx.addIssue({ code: "custom", message: t.id + ": first does not match surface " + t.surface });
  });

const specSchema = z.object({ $comment: z.string().optional(), tasks: z.array(task).min(1) }).strict();

export type Invocation = z.infer<typeof invocation>;
export type Claim = z.infer<typeof claim>;
export type ItemClaim = z.infer<typeof itemClaim>;
export type Expectation = z.infer<typeof expectation>;
export type Ask = z.infer<typeof ask>;
export type Edit = z.infer<typeof edit>;
export type Turn = z.infer<typeof turn>;
export type Task = z.infer<typeof task>;
export type Spec = z.infer<typeof specSchema>;
/** Path -> lines of every file of a repository as the oracle expects it at one point of a task. */
export type Tree = Map<string, string[]>;

export const isAsk = (t: Turn): t is Ask => "intent" in t;
export const rootOf = (t: Turn): string => ("worktree" in t ? t.worktree : (t.in ?? "main"));

export function readTree(dir: string): Tree {
  const tree: Tree = new Map();
  const walk = (d: string) => {
    for (const n of readdirSync(d).sort()) {
      const p = join(d, n);
      const st = lstatSync(p);
      if (st.isSymbolicLink()) throw new Error("symlink in fixture: " + p);
      if (st.isDirectory()) walk(p);
      else tree.set(relative(dir, p), readFileSync(p, "utf8").split("\n"));
    }
  };
  walk(dir);
  return tree;
}

export function applyEdits(tree: Tree, edits: readonly Edit[]): Tree {
  const t = new Map(tree);
  for (const e of edits) {
    if ("write" in e) t.set(e.path, e.write.split("\n"));
    else {
      const old = t.get(e.path);
      if (old === undefined) throw new Error("edit of a missing file " + e.path);
      t.delete(e.path);
      if ("renameTo" in e) t.set(e.renameTo, old);
    }
  }
  return t;
}

const fileOf = (t: string) => t.slice(0, t.indexOf(":"));

/** Problems of a claim against a tree it is grounded in: a missing file, line or ground text. */
function groundProblems(c: Claim | ItemClaim, tree: Tree): string[] {
  const out: string[] = [];
  if ("cites" in c) {
    const lines = tree.get(c.cites.file);
    if (lines === undefined) out.push("cites missing file " + c.cites.file);
    else if (c.cites.from > c.cites.to || c.cites.to > lines.length) out.push("cites lines out of range in " + c.cites.file);
    return out;
  }
  if (c.target !== undefined && !tree.has(fileOf(c.target))) out.push("target file missing: " + c.target);
  for (const g of c.ground) {
    const l = tree.get(g.file)?.[g.line - 1];
    if (l === undefined) out.push("ground line missing: " + g.file + ":" + g.line);
    else if (g.col !== undefined ? !l.slice(g.col - 1).startsWith(g.text) : !l.includes(g.text)) out.push("ground text not at " + g.file + ":" + g.line + (g.col ? ":" + g.col : "") + ": " + g.text);
  }
  return out;
}

/** The tree each ask of a task is judged on, in order: its worktree's, after the edits made there before it. A worktree starts from the fixture as committed. */
export function askTrees(t: Task, fixtureTree: Tree): Tree[] {
  const roots = new Map([["main", fixtureTree]]);
  const out: Tree[] = [];
  for (const x of t.turns) {
    if (isAsk(x)) out.push(roots.get(rootOf(x))!);
    else if ("worktree" in x) roots.set(x.worktree, fixtureTree);
    else roots.set(rootOf(x), applyEdits(roots.get(rootOf(x))!, x.edit));
  }
  return out;
}

/** Parses tasks.json and checks every claim, subject and candidate against its fixture, edits applied. */
export function loadSpec(dir: string, text = readFileSync(join(dir, "tasks.json"), "utf8")): { spec: Spec; trees: Map<string, Tree> } {
  const spec = specSchema.parse(JSON.parse(text));
  const problems: string[] = [];
  const ids = spec.tasks.map((t) => t.id);
  const dup = ids.find((id, i) => ids.indexOf(id) !== i);
  if (dup !== undefined) problems.push("duplicate task id " + dup);
  // leakage: a family, a fixture or an intent belongs to one split
  const owner = new Map<string, string>();
  const trees = new Map<string, Tree>();
  for (const t of spec.tasks) {
    const keys = [["family", t.family], ["fixture", t.fixture], ...t.turns.filter(isAsk).map((a) => ["intent", a.intent])];
    for (const [kind, key] of keys) {
      const k = kind + " " + key;
      const s = owner.get(k);
      if (s !== undefined && s !== t.split) problems.push(t.id + ": " + kind + " " + key + " is in both splits");
      owner.set(k, t.split!);
    }
    const root = resolve(dir, t.fixture);
    if (!existsSync(root)) {
      problems.push(t.id + ": no fixture " + t.fixture);
      continue;
    }
    if (!trees.has(t.fixture)) trees.set(t.fixture, readTree(root));
    let at: Tree[];
    try {
      at = askTrees(t, trees.get(t.fixture)!);
    } catch (e) {
      problems.push(t.id + ": " + String(e instanceof Error ? e.message : e));
      continue;
    }
    t.turns.filter(isAsk).forEach((a, i) => {
      const tree = at[i]!;
      const where = t.id + " ask " + (i + 1) + ": ";
      if ("answer" in a.expect) {
        const x = a.expect.answer;
        for (const s of x.subject ?? []) if (!tree.has(fileOf(s))) problems.push(where + "subject file missing: " + s);
        const fixtureTree = trees.get(t.fixture)!;
        // counterevidence about removed code (no symbol any more) is grounded in the fixture as committed
        for (const c of x.require) {
          const a = groundProblems(c, tree);
          if (a.length > 0 && !(c.counter && groundProblems({ ...c, ...("cites" in c ? {} : { target: undefined }) }, fixtureTree).length === 0)) for (const p of a) problems.push(where + p);
        }
        // a forbidden claim may be about code an edit removed: it is grounded in the tree asked on or the fixture as committed
        for (const c of x.forbid) {
          const a = groundProblems({ ...c, target: undefined }, tree);
          const b = groundProblems({ ...c, target: undefined }, fixtureTree);
          if (a.length > 0 && b.length > 0) for (const p of a) problems.push(where + p);
        }
      } else for (const c of a.expect.error.candidates) if (!tree.has(fileOf(c))) problems.push(where + "candidate file missing: " + c);
    });
  }
  if (problems.length > 0) throw new Error("tasks.json: " + problems.join("; "));
  return { spec, trees };
}

export interface Item {
  section: string;
  text: string;
  tokens: string[];
  targets: string[];
  at: number | null;
  col: number | null;
  span: [number, number] | null;
}
export interface Citation {
  file: string | null;
  line: number;
  text: string;
  /** "N| text" prints the line as it is; a slice's "N [role] text" prints it trimmed. */
  exact: boolean;
}
export interface Parsed {
  header: string | null;
  subject: string[];
  items: Item[];
  citations: Citation[];
}

const token = (w: string) => w.replace(/^[(\[{'"]+/, "").replace(/[)\]}:,;'"]+$/, "");
const isTarget = (t: string) => {
  const i = t.indexOf(":");
  return i > 0 && i < t.length - 1 && /[./]/.test(t.slice(0, i)) && !t.slice(i + 1).startsWith("/");
};

function item(section: string, text: string): Item {
  const tokens = text.split(/\s+/).filter((w) => w !== "").map(token).filter((w) => w !== "");
  const lead = /^\s*(\d+):(\d+)\s/.exec(text);
  const at = /\bat (?:line (\d+)\b|\S+?:(\d+)\b)/.exec(text);
  const span = /\blines (\d+)-(\d+)\b/.exec(text);
  return {
    section,
    text,
    tokens,
    targets: tokens.filter(isTarget),
    at: lead ? Number(lead[1]) : at ? Number(at[1] ?? at[2]) : null,
    col: lead ? Number(lead[2]) : null,
    span: span ? [Number(span[1]), Number(span[2])] : null,
  };
}

/** Sections ("## Title (n)" or a "Next:" line), their items, and the source lines the output cites with their file. */
export function parse(text: string): Parsed {
  let header: string | null = null;
  let section = "";
  let file: string | null = null;
  const items: Item[] = [];
  const citations: Citation[] = [];
  for (const l of text.split("\n")) {
    if (l.trim() === "") continue;
    if (/^# /.test(l) && header === null) {
      header = l;
      items.push(item("", l));
      continue;
    }
    const h = /^## (.*)$/.exec(l);
    if (h) {
      section = h[1]!.replace(/ \([^)]*\)$/, "").trim();
      const t = item(section, l).targets[0];
      file = t === undefined ? null : fileOf(t);
      items.push(item(section, l));
      continue;
    }
    if (/^[A-Z][A-Za-z ]*:$/.test(l)) {
      section = l.slice(0, -1);
      file = null;
      continue;
    }
    const exact = /^ *(\d+)\|(?: (.*))?$/.exec(l);
    if (exact) {
      citations.push({ file, line: Number(exact[1]), text: exact[2] ?? "", exact: true });
      continue;
    }
    const sliced = /^\s+(\d+) \[[a-z-]+\] (.*)$/.exec(l);
    if (sliced) {
      citations.push({ file, line: Number(sliced[1]), text: sliced[2]!, exact: false });
      continue;
    }
    items.push(item(section, l));
  }
  return { header, subject: header === null ? [] : item("", header).targets, items, citations };
}

function subsequence(tokens: string[], words: string[]): boolean {
  let i = 0;
  for (const t of tokens) if (i < words.length && t === words[i]) i++;
  return i === words.length;
}

/** Sections that suggest the next call rather than state a fact: a claim matches there only when it names the section. */
const HINTS = new Set(["Next", "Try"]);

export function matches(it: Item, c: ItemClaim): boolean {
  return (
    (c.section === undefined ? !HINTS.has(it.section) : it.section === c.section) &&
    (c.target === undefined || it.targets[0] === c.target) &&
    (c.at === undefined || it.at === c.at) &&
    (c.col === undefined || it.col === c.col) &&
    (c.span === undefined || (it.span !== null && it.span[0] === c.span[0] && it.span[1] === c.span[1])) &&
    subsequence(it.tokens, c.words ?? [])
  );
}

export type Outcome = "correct" | "missing-evidence" | "wrong" | "no-answer" | "unsupported" | "harness-error";
export interface Judgment {
  outcome: Outcome;
  reasons: string[];
  /** Required claims, and how many the answer has; the counterevidence among them. */
  required: number;
  matched: number;
  counterRequired: number;
  counterMatched: number;
  /** Output items a forbidden claim matches. */
  forbiddenHits: number;
  /** Items of closed sections that no required claim accounts for. */
  extras: number;
  /** Items of closed sections. */
  closedItems: number;
  citations: number;
  invalidCitations: number;
}

/** The last answer the agent accepted (or the last base output when none succeeded) and whether it succeeded. */
export interface Final {
  ok: boolean;
  text: string;
}

const short = (s: string) => (s.length > 160 ? s.slice(0, 157) + "..." : s);

/** Judges one final answer against an expectation on the tree it was asked on. */
export function judge(expect: Expectation, final: Final | null, tree: Tree): Judgment {
  const j: Judgment = { outcome: "correct", reasons: [], required: 0, matched: 0, counterRequired: 0, counterMatched: 0, forbiddenHits: 0, extras: 0, closedItems: 0, citations: 0, invalidCitations: 0 };
  if ("error" in expect) {
    const e = expect.error;
    if (final === null) return { ...j, outcome: "no-answer", reasons: ["no call"] };
    if (final.ok) return { ...j, outcome: "wrong", reasons: ["unexpected success"] };
    const p = parse(final.text);
    if (!final.text.includes(e.quotes)) j.reasons.push("error does not name " + e.quotes);
    const named = new Set(p.items.flatMap((i) => i.targets));
    for (const c of e.candidates) if (!named.has(c)) j.reasons.push("candidate not listed: " + c);
    if (p.header !== null) j.reasons.push("error output has an answer header: " + short(p.header));
    return { ...j, outcome: j.reasons.length === 0 ? "correct" : "wrong" };
  }
  const x = expect.answer;
  j.required = x.require.length;
  j.counterRequired = x.require.filter((c) => c.counter).length;
  if (final === null || !final.ok) return { ...j, outcome: "no-answer", reasons: ["no successful answer"] };
  const p = parse(final.text);
  const wrong: string[] = [];
  const missing: string[] = [];
  j.citations = p.citations.length;
  for (const c of p.citations) {
    const src = c.file === null ? undefined : tree.get(c.file)?.[c.line - 1];
    const ok = src !== undefined && (c.exact ? src.trimEnd() === c.text.trimEnd() : src.trim() === c.text.trim());
    if (!ok) {
      j.invalidCitations++;
      wrong.push("invalid citation " + (c.file ?? "?") + ":" + c.line + ": " + short(c.text));
    }
  }
  if (x.subject !== undefined && JSON.stringify(p.subject) !== JSON.stringify(x.subject)) wrong.push("subject " + JSON.stringify(p.subject) + " is not " + JSON.stringify(x.subject));
  for (const f of x.forbid)
    for (const it of p.items.filter((i) => matches(i, f))) {
      j.forbiddenHits++;
      wrong.push("forbidden claim: " + short(it.text.trim()));
    }
  const items = (c: ItemClaim) => p.items.filter((i) => matches(i, c));
  const hit = (c: Claim) => {
    j.matched++;
    if (c.counter) j.counterMatched++;
  };
  for (const c of x.require) {
    if ("cites" in c) {
      const cited = new Set(p.citations.filter((x) => x.file === c.cites.file).map((x) => x.line));
      const lost = [];
      for (let l = c.cites.from; l <= c.cites.to; l++) if (!cited.has(l)) lost.push(l);
      if (lost.length === 0) hit(c);
      else missing.push("lines not cited: " + c.cites.file + ":" + lost.join(","));
      continue;
    }
    if (items(c).length > 0) {
      hit(c);
      continue;
    }
    // the same target in the same section stating another value of the same kind (call line, column, span) contradicts the claim; an item that states none does not
    const differs = (i: Item) =>
      (c.at !== undefined && i.at !== null && i.at !== c.at) ||
      (c.col !== undefined && i.col !== null && i.col !== c.col) ||
      (c.span !== undefined && i.span !== null && (i.span[0] !== c.span[0] || i.span[1] !== c.span[1]));
    const near = c.target === undefined ? [] : p.items.filter((i) => (c.section === undefined || i.section === c.section) && i.targets[0] === c.target && i.text !== p.header && differs(i));
    if (near.length > 0) wrong.push("contradicts " + describe(c) + ": " + short(near[0]!.text.trim()));
    else missing.push("missing " + describe(c));
  }
  for (const s of x.closed) {
    const inSection = p.items.filter((i) => i.section === s && !/^## /.test(i.text) && !/^\s*none\b/.test(i.text));
    if (!p.items.some((i) => i.section === s)) missing.push("section absent: " + s);
    const own = x.require.filter((c): c is ItemClaim => !("cites" in c) && c.section === s);
    for (const it of inSection) {
      j.closedItems++;
      if (!own.some((c) => matches(it, c))) {
        j.extras++;
        wrong.push("unexpected item in " + s + ": " + short(it.text.trim()));
      }
    }
  }
  j.reasons = [...wrong, ...missing];
  j.outcome = wrong.length > 0 ? "wrong" : missing.length > 0 ? "missing-evidence" : "correct";
  return j;
}

function describe(c: ItemClaim): string {
  return [c.section !== undefined ? "[" + c.section + "]" : "", c.target ?? "", c.at !== undefined ? "at " + c.at + (c.col ? ":" + c.col : "") : "", c.span ? "lines " + c.span.join("-") : "", c.words?.join(" ") ?? ""].filter((s) => s !== "").join(" ");
}
