import { expect, test } from "bun:test";
import { join } from "node:path";
import { check, fill, listed, outcomeOf, outsideProject, pairs, pick } from "./agent.ts";
import { type Expectation, type Tree, askTrees, judge, loadSpec, parse } from "./oracle.ts";

const OVERLOADS =
  'skim: "Calc.add" names 3 symbols, none is chosen: pass one of src/main/java/app/Calc.java:Calc.add (method, lines 4-6: public int add(int a, int b)), src/main/java/app/Calc.java:Calc.add@8 (method, lines 8-10: public double add(double a, double b)), src/main/java/app/Calc.java:Calc.add@12 (method, lines 12-14: public int add(int a, int b, int c))';

test("an ambiguity error lists each target with the signature that tells it apart", () => {
  const l = listed(OVERLOADS);
  expect(l.map((x) => x.target)).toEqual(["src/main/java/app/Calc.java:Calc.add", "src/main/java/app/Calc.java:Calc.add@8", "src/main/java/app/Calc.java:Calc.add@12"]);
  expect(pick(l, "Calc.add", "double a")).toBe("src/main/java/app/Calc.java:Calc.add@8");
  // without the intent's choice nothing is guessed
  expect(pick(l, "Calc.add")).toBeNull();
});

test("a listing without signatures cannot single out an overload", () => {
  const discover = "## Symbols (3)\nsrc/main/java/app/Calc.java:Calc.add  [method, exported] lines 4-6\nsrc/main/java/app/Calc.java:Calc.add@8  [method, exported] lines 8-10\n";
  expect(pick(listed(discover), "Calc.add", "double a")).toBeNull();
});

test("candidates and symbol lines are read, and a short name matches a qualified suffix", () => {
  expect(pick(listed('skim: no symbol "B.m" in py/a.py; candidates: py/a.py:A.B, py/a.py:A.B.m, py/a.py:m'), "py/a.py:B.m")).toBe("py/a.py:A.B.m");
  expect(pick(listed("ts/a.ts:größe  [function, exported] lines 1-3  (n: number) => number\n"), "größe")).toBe("ts/a.ts:größe");
});

const { spec, trees } = loadSpec(join(import.meta.dir, "agent"));
const task = (id: string) => spec.tasks.find((t) => t.id === id)!;
const expectOf = (id: string, ask = 0) => (task(id).turns.filter((t) => "intent" in t)[ask] as { expect: Expectation }).expect;
const treeOf = (id: string): Tree => trees.get(task(id).fixture)!;
const trees0 = (fixture: string): Tree => trees.get(fixture)!;
const ok = (text: string) => ({ ok: true, text });

const ADD8 = `# context of src/main/java/app/Calc.java:Calc.add@8
confidence: medium (scope, syntax; min 0.85)

## Symbol
src/main/java/app/Calc.java:Calc.add@8  [method, exported] lines 8-10
signature: public double add(double a, double b)

## Source src/main/java/app/Calc.java:8-10
8|     public double add(double a, double b) {
9|         return a + b;
10|     }

## Callers (1)
src/main/java/app/Calc.java:Calc.use  via calls at line 17

Next:
  skim outline src/main/java/app/Calc.java
`;

test("the oracle accepts an answer that has every required claim and nothing it forbids", () => {
  const j = judge(expectOf("cli-overload"), ok(ADD8), treeOf("cli-overload"));
  expect(j.outcome).toBe("correct");
  expect(j.reasons).toEqual([]);
  expect(j.matched).toBe(j.required);
  expect(j.invalidCitations).toBe(0);
});

test("the old judge text with the wrong symbol is wrong, not useful", () => {
  // the first line the substring judge looked for, followed by the int overload's facts
  const text = ADD8.replace("lines 8-10\nsignature: public double add(double a, double b)", "lines 4-6\nsignature: public int add(int a, int b)");
  const j = judge(expectOf("cli-overload"), ok(text), treeOf("cli-overload"));
  expect(j.outcome).toBe("wrong");
  expect(j.reasons.some((r) => r.startsWith("contradicts [Symbol] src/main/java/app/Calc.java:Calc.add@8"))).toBe(true);
});

test("the right name in the wrong file is the wrong subject", () => {
  const text = "# references to ts/a.ts:dup: 1 of 1 call\n\n## ts/b.ts (1)\n   8:20 [call] in ts/b.ts:both: return first() + dup();\n";
  const j = judge(expectOf("cli-duplicate"), ok(text), treeOf("cli-duplicate"));
  expect(j.outcome).toBe("wrong");
  expect(j.reasons[0]).toStartWith("subject");
});

test("an edge the source does not have is wrong, even next to every right one", () => {
  const text = ADD8.replace("## Callers (1)\nsrc/main/java/app/Calc.java:Calc.use  via calls at line 17", "## Callers (2)\nsrc/main/java/app/Calc.java:Calc.use  via calls at line 17\nsrc/main/java/app/Other.java:Other.twice  via calls at line 9");
  const j = judge(expectOf("cli-overload"), ok(text), treeOf("cli-overload"));
  expect(j.outcome).toBe("wrong");
  expect(j.reasons.some((r) => r.startsWith("forbidden claim: src/main/java/app/Other.java:Other.twice"))).toBe(true);
});

test("the aliased import's call is not a reference to ts/b.ts:dup", () => {
  const text = "# references to ts/b.ts:dup: 2 of 2 call\n\n## ts/b.ts (2)\n   8:10 [call] in ts/b.ts:both: return first() + dup();\n   8:20 [call] in ts/b.ts:both: return first() + dup();\n";
  const j = judge(expectOf("cli-duplicate"), ok(text), treeOf("cli-duplicate"));
  expect(j.outcome).toBe("wrong");
  expect(j.reasons[0]).toStartWith("forbidden claim:");
});

test("a span or call line that is off is a contradiction, and a cited line must be the source line", () => {
  const span = judge(expectOf("cli-overload"), ok(ADD8.replace("lines 8-10", "lines 8-11")), treeOf("cli-overload"));
  expect(span.outcome).toBe("wrong");
  const at = judge(expectOf("cli-overload"), ok(ADD8.replace("at line 17", "at line 16")), treeOf("cli-overload"));
  expect(at.outcome).toBe("wrong");
  const cite = judge(expectOf("cli-overload"), ok(ADD8.replace("9|         return a + b;", "9|         return a - b;")), treeOf("cli-overload"));
  expect(cite.outcome).toBe("wrong");
  expect(cite.invalidCitations).toBe(1);
});

test("show pads line numbers to the widest one; padded lines are citations", () => {
  const text = "# show ts/ledger/accounts.ts:Account.deposit\n\n## ts/ledger/accounts.ts:Account.deposit [symbol method] lines 7-10\n 7|   deposit(amount: number): void {\n 8|     if (amount <= 0) throw new Error(\"bad amount\");\n 9|     this.balance += amount;\n10|   }\n";
  const j = judge(expectOf("h-ledger-show-deposit"), ok(text), treeOf("h-ledger-show-deposit"));
  expect([j.outcome, j.citations, j.invalidCitations]).toEqual(["correct", 4, 0]);
});

test("naming the target without a span is missing the span, not contradicting it", () => {
  const listed = judge(expectOf("h-notify-nl-text"), ok("# explore x\n\n## match notify/dispatch.py:notify_user: Callees (1)\nnotify/channels.py:send_sms  via calls at line 8\n"), treeOf("h-notify-nl-text"));
  expect(listed.outcome).toBe("missing-evidence");
  const off = judge(expectOf("h-notify-nl-text"), ok("# explore x\n\n## discover: Symbols (1)\nnotify/channels.py:send_sms  [function] lines 10-12\n"), treeOf("h-notify-nl-text"));
  expect(off.outcome).toBe("wrong");
});

test("an irrelevant item in a closed section is an unsupported claim", () => {
  const text = ADD8.replace("## Callers (1)\nsrc/main/java/app/Calc.java:Calc.use  via calls at line 17", "## Callers (2)\nsrc/main/java/app/Calc.java:Calc.use  via calls at line 17\npy/a.py:caller  via calls at line 10");
  const j = judge(expectOf("cli-overload"), ok(text), treeOf("cli-overload"));
  expect(j.outcome).toBe("wrong");
  expect([j.extras, j.closedItems]).toEqual([1, 2]);
});

test("a failure on a binary without the needed capability is unsupported; a wrong answer stays wrong", () => {
  const missing = judge(expectOf("cli-contract"), { ok: false, text: "skim: unknown command: contract" }, treeOf("cli-contract"));
  expect(outcomeOf(missing, "contract", new Set(["context"]))).toBe("unsupported");
  expect(outcomeOf(missing, "contract", new Set(["contract"]))).toBe("no-answer");
  const wrong = judge(expectOf("cli-overload"), ok(ADD8.replace("lines 8-10", "lines 8-11")), treeOf("cli-overload"));
  expect(outcomeOf(wrong, "context", new Set())).toBe("wrong");
  expect(outcomeOf({ ...wrong, outcome: "correct" }, "context", new Set())).toBe("correct");
});

test("compare accepts only clean, complete runs of the same tasks, oracle, runner and configuration", () => {
  const ask = { transcript: [], judgment: { outcome: "correct" } };
  const sample = (task: string, rep = 1, over = {}) => ({ rep, task, outcome: "correct", calls: 1, invalid: 0, recovered: false, tokens: 1, asks: [ask], harnessError: null, index: null, ...over });
  const all = (reps: number) => ["a", "b"].flatMap((t) => Array.from({ length: reps }, (_, i) => sample(t, i + 1)));
  const run = (over: Record<string, unknown> = {}) => ({ format: 1, label: "x", split: "all", reps: 2, tasksSha256: "t", oracleSha256: "o", agentSha256: "g", fixtureSha256: { f: "h" }, config: { maxCalls: 6, callTimeoutMs: 1, bun: "1", platform: "p", tmp: "/t" }, repeatable: true, unstable: [], harnessErrors: [], samples: all(2), summary: { all: { tasks: 2 } }, ...over });
  const load = (over?: Record<string, unknown>) => check(run(over), "r");
  const ps = pairs(load(), load({ label: "y" }));
  expect(ps.map((p) => p.task)).toEqual(["a", "b"]);
  for (const [over, why] of [
    [{ oracleSha256: "o2" }, "oracle"],
    [{ tasksSha256: "t2" }, "tasks"],
    [{ agentSha256: "g2" }, "runner"],
    [{ fixtureSha256: { f: "h2" } }, "fixtures"],
    [{ config: { maxCalls: 7, callTimeoutMs: 1, bun: "1", platform: "p", tmp: "/t" } }, "configuration"],
    [{ split: "tuning" }, "split"],
    [{ reps: 1, samples: all(1) }, "reps"],
    [{ samples: all(2).filter((s) => s.task === "a"), summary: { all: { tasks: 1 } } }, "tasks in only one run"],
  ] as [Record<string, unknown>, string][]) expect(() => pairs(load(), load(over))).toThrow(why);
  for (const [over, why] of [
    [{ format: 2 }, "format"],
    [{ samples: all(2).slice(1) }, "missing sample a#1"],
    [{ samples: [...all(2), sample("a", 2)] }, "duplicate sample a#2"],
    [{ samples: all(2).map((s) => (s.task === "b" && s.rep === 2 ? sample("b", 3) : s)) }, "outside 1..2"],
    [{ unstable: ["a"], repeatable: false }, "not repeatable"],
    [{ repeatable: false }, "not repeatable"],
    [{ harnessErrors: [{ task: "a" }] }, "harness errors"],
    [{ samples: all(2).map((s) => (s.task === "a" ? { ...s, harnessError: "x", outcome: "harness-error" } : s)) }, "harness errors"],
    [{ samples: [] }, "no samples"],
    [{ samples: [{ task: "a", rep: 1, outcome: "correct", asks: [] }] }, "malformed sample"],
    [{ summary: { all: { tasks: 3 } } }, "summary counts"],
    [{ config: undefined }, "bad config"],
    [{ agentSha256: undefined }, "missing agentSha256"],
  ] as [Record<string, unknown>, string][]) expect(() => load(over)).toThrow(why);
  expect(() => check(null, "r")).toThrow("not a result object");
});

test("an answer without a required claim is missing evidence, not correct", () => {
  const j = judge(expectOf("cli-overload"), ok(ADD8.replace("9|         return a + b;\n", "")), treeOf("cli-overload"));
  expect(j.outcome).toBe("missing-evidence");
  expect(j.reasons).toEqual(["lines not cited: src/main/java/app/Calc.java:9"]);
  const noCallers = judge(expectOf("cli-overload"), ok(ADD8.slice(0, ADD8.indexOf("## Callers"))), treeOf("cli-overload"));
  expect(noCallers.outcome).toBe("missing-evidence");
});

test("a slice without the guard that decides the effect is missing evidence", () => {
  const tree: Tree = new Map([["s.ts", ["export function pay(u: string | null) {", "  if (!u) return;", "  send(u);", "}"]]]);
  const expectation: Expectation = { answer: { require: [{ cites: { file: "s.ts", from: 2, to: 3 } }], forbid: [], closed: [] } };
  const slice = (lines: string) => ok("# forward slice from s.ts:pay (1 symbols)\n\n## s.ts:pay [function] lines 1-4, depth 0\n" + lines);
  expect(judge(expectation, slice("     2 [guard] if (!u) return;\n     3 [sink] send(u);\n"), tree).outcome).toBe("correct");
  const j = judge(expectation, slice("     3 [sink] send(u);\n"), tree);
  expect(j.outcome).toBe("missing-evidence");
  expect(j.reasons).toEqual(["lines not cited: s.ts:2"]);
});

test("a counterexample the task names must be present: the declared route with no handler", () => {
  const text = "# surface of payments: 1 service\n\n## payments: unknown (1)\nqueue-consume with a topic not read from source at payments/app/consumer.py:5 (payments/app/consumer.py:run)\n";
  expect(judge(expectOf("cli-surface-unknown"), ok(text), treeOf("cli-surface-unknown")).outcome).toBe("missing-evidence");
  const flagged = text + "POST /payments declared at payments/openapi.yaml:7 has no handler indexed\n";
  expect(judge(expectOf("cli-surface-unknown"), ok(flagged), treeOf("cli-surface-unknown")).outcome).toBe("wrong");
});

test("an expected error must quote the input; success or a different error is not the answer", () => {
  const e = expectOf("cli-absent");
  const t = treeOf("cli-absent");
  expect(judge(e, { ok: false, text: 'skim: invalid target "qqzz": expected <relpath>:<qualifiedName>' }, t).outcome).toBe("correct");
  expect(judge(e, ok("# symbols matching \"qqzz\"\n\n## Matches (0)\nno matches\n"), t).outcome).toBe("wrong");
  expect(judge(e, { ok: false, text: "skim: unknown command: context" }, t).outcome).toBe("wrong");
  expect(judge(e, null, t).outcome).toBe("no-answer");
});

test("an unexpected error or no answer scores nothing", () => {
  const j = judge(expectOf("cli-overload"), { ok: false, text: OVERLOADS }, treeOf("cli-overload"));
  expect(j.outcome).toBe("no-answer");
  expect(j.matched).toBe(0);
  expect(judge(expectOf("cli-overload"), null, treeOf("cli-overload")).outcome).toBe("no-answer");
});

test("a stale answer about code an edit changed fails on the tree the question was asked on", () => {
  const tree = new Map(treeOf("cli-overload"));
  tree.set("src/main/java/app/Calc.java", tree.get("src/main/java/app/Calc.java")!.map((l, i) => (i === 8 ? "        return b + a;" : l)));
  const j = judge(expectOf("cli-overload"), ok(ADD8), tree);
  expect(j.outcome).toBe("wrong");
  expect(j.reasons[0]).toStartWith("invalid citation src/main/java/app/Calc.java:9");
});

test("a claim not grounded in the fixture is refused when the tasks are loaded", () => {
  const raw = JSON.parse(JSON.stringify(spec));
  raw.tasks[0].turns[0].expect.answer.require[0].ground[0].text = "public float add(float a, float b)";
  expect(() => loadSpec(join(import.meta.dir, "agent"), JSON.stringify(raw))).toThrow("ground text not at src/main/java/app/Calc.java:8");
  const split = JSON.parse(JSON.stringify(spec));
  split.tasks[1].split = "holdout";
  split.tasks[1].family = "overload";
  expect(() => loadSpec(join(import.meta.dir, "agent"), JSON.stringify(split))).toThrow("is in both splits");
});

test("the parser reads sections, item locations and the file of cited lines", () => {
  const p = parse(ADD8);
  expect(p.subject).toEqual(["src/main/java/app/Calc.java:Calc.add@8"]);
  expect(p.citations.map((c) => [c.file, c.line])).toEqual([["src/main/java/app/Calc.java", 8], ["src/main/java/app/Calc.java", 9], ["src/main/java/app/Calc.java", 10]]);
  const caller = p.items.find((i) => i.section === "Callers" && i.targets.length > 0)!;
  expect([caller.targets[0], caller.at]).toEqual(["src/main/java/app/Calc.java:Calc.use", 17]);
  expect(p.items.some((i) => i.section === "Next")).toBe(true);
});

test("the corpus has at least 100 tasks, both splits, and no family, fixture or intent in both", () => {
  expect(spec.tasks.length).toBeGreaterThanOrEqual(100);
  const of = (sp: string) => spec.tasks.filter((t) => t.split === sp);
  expect(of("holdout").length).toBeGreaterThan(0);
  for (const key of [(t: (typeof spec.tasks)[number]) => t.family, (t: (typeof spec.tasks)[number]) => t.fixture]) {
    const tuning = new Set(of("tuning").map(key));
    expect(of("holdout").filter((t) => tuning.has(key(t)))).toEqual([]);
  }
  const intents = (sp: string) => of(sp).flatMap((t) => t.turns.flatMap((x) => ("intent" in x ? [x.intent] : [])));
  expect(intents("holdout").filter((i) => intents("tuning").includes(i))).toEqual([]);
  const raw = JSON.parse(JSON.stringify(spec));
  raw.tasks.find((t: { split: string }) => t.split === "holdout").turns.find((x: object) => "intent" in x).intent = spec.tasks[0]!.turns[0]!.intent;
  expect(() => loadSpec(join(import.meta.dir, "agent"), JSON.stringify(raw))).toThrow("is in both splits");
});

test("each ask is judged on its worktree's tree: an edit in one worktree is not seen in another", () => {
  const t = spec.tasks.find((t) => t.id === "t-shop-worktree")!;
  const [edited, untouched] = askTrees(t, treeOf("t-shop-worktree"));
  expect(edited!.get("src/steuer.ts")![1]).toBe("  return 0;");
  expect(untouched!.get("src/steuer.ts")).toEqual(treeOf("t-shop-worktree").get("src/steuer.ts"));
});

test("a deleted file's old answer is stale after the delete, and the error must name the file", () => {
  const t = spec.tasks.find((t) => t.id === "t-shop-delete")!;
  const after = (t.turns[2] as { expect: Expectation }).expect;
  expect(judge(after, { ok: false, text: 'skim: "py/inventory.py" is not an indexed source file' }, askTrees(t, treeOf("t-shop-delete"))[1]!).outcome).toBe("correct");
  expect(judge(after, ok("# context of py/inventory.py:reserve\n\n## Symbol\npy/inventory.py:reserve  [function, exported] lines 8-12\n"), askTrees(t, treeOf("t-shop-delete"))[1]!).outcome).toBe("wrong");
  expect(judge(after, { ok: false, text: 'skim: invalid target "reserve"' }, askTrees(t, treeOf("t-shop-delete"))[1]!).outcome).toBe("wrong");
});

test("counterevidence counts only when the answer says none, and a removed caller is forbidden", () => {
  const t = spec.tasks.find((t) => t.id === "t-shop-edit-tax")!;
  const after = (t.turns[2] as { expect: Expectation }).expect;
  const tree = askTrees(t, treeOf("t-shop-edit-tax"))[1]!;
  const none = judge(after, ok("# callers of src/steuer.ts:berechneSteuer (depth 1)\n\n## Callers (0)\nnone in the project\n"), tree);
  expect([none.outcome, none.counterMatched, none.counterRequired]).toEqual(["correct", 1, 1]);
  const stale = judge(after, ok("# callers of src/steuer.ts:berechneSteuer (depth 1)\n\n## Callers (1)\nsrc/cart.ts:total  [function] via calls at line 20\n"), tree);
  expect(stale.outcome).toBe("wrong");
  expect(stale.counterMatched).toBe(0);
});

test("a suggested next command is not evidence", () => {
  const e: Expectation = { answer: { require: [{ target: "ts/a.ts:größe", ground: [{ file: "ts/a.ts", line: 1, text: "größe" }] }], forbid: [], closed: [] } };
  expect(judge(e, ok("# explore \"x\"\n\nNext:\n  skim context ts/a.ts:größe\n"), treeOf("cli-unicode")).outcome).toBe("missing-evidence");
});

test("a follow-up ask uses the first target the previous answer listed, and has no first call without one", () => {
  expect(fill(["query", "callers", "{prev}"], "# callers of src/steuer.ts:berechneSteuer (depth 1)\nconfidence: high\n\n## Callers (1)\nsrc/cart.ts:total  [function] via calls at line 20\n")).toEqual(["query", "callers", "src/cart.ts:total"]);
  expect(fill({ tool: "skim_context", args: { target: "{prev}" } }, null)).toBeNull();
  expect(fill(["context", "x:y"], null)).toEqual(["context", "x:y"]);
});

test("a task copy inside a project is refused: skim would resolve that project's modules", () => {
  expect(outsideProject(join(import.meta.dir, "agent", "x"))).toBe(join(import.meta.dir, "node_modules"));
});

test("no task is satisfied by an empty answer, by an answer to another task, or by success where an error is due", () => {
  for (const t of spec.tasks) {
    const trees = askTrees(t, trees0(t.fixture));
    t.turns
      .filter((x) => "intent" in x)
      .forEach((a, i) => {
        const e = (a as { expect: Expectation }).expect;
        const j = judge(e, ok("# answer\n"), trees[i]!);
        expect([t.id, j.outcome]).not.toEqual([t.id, "correct"]);
      });
  }
});

test("the original cohort keeps its 19 inputs and intents", () => {
  const orig = spec.tasks.filter((t) => t.cohort === "original");
  expect(orig.length).toBe(19);
  expect(orig.every((t) => t.turns.length === 1)).toBe(true);
});
