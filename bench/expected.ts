import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { z } from "zod";

const location = z.object({ file: z.string().min(1), line: z.int().min(1) }).strict();

const finding = z
  .object({
    id: z.string().regex(/^[a-z]+-[a-z]+-\d{2}$/),
    category: z.enum(["taint", "architecture", "unused", "idempotency"]),
    rule: z.enum([
      "sql-injection",
      "command-injection",
      "forbidden-layer",
      "circular",
      "dev-dependency",
      "unused-export",
      "unused-file",
      "unused-dependency",
      "unused-class-member",
      "unused-enum-member",
      "idempotency",
    ]),
    language: z.enum(["typescript", "python", "go", "java"]),
    file: z.string().min(1),
    line: z.int().min(1),
    shouldFlag: z.boolean(),
    note: z.string().min(1),
    /** Other locations that count as the same finding (the source end of a cross-function flow). */
    alsoAccept: z.array(location).optional(),
    /** Neither a miss nor a false positive: matching findings are not counted. */
    optional: z.literal(true).optional(),
  })
  .strict();

const symbol = z.object({ file: z.string().min(1), name: z.string().min(1), line: z.int().min(1) }).strict();

const callEdge = z
  .object({
    id: z.string().regex(/^callgraph-[a-z]+-\d{2}$/),
    language: z.enum(["typescript", "python", "go", "java"]),
    kind: z.enum(["typed-receiver", "interface-dispatch", "aliased-import"]),
    expected: z.boolean(),
    caller: symbol,
    callee: symbol,
    callLine: z.int().min(1).nullable(),
    note: z.string().min(1),
  })
  .strict()
  .refine((e) => e.expected === (e.callLine !== null), "an expected edge has a call line, an absent edge none");

const ExpectedSchema = z
  .object({
    description: z.string().min(1),
    lineTolerance: z.int().min(0),
    findings: z.array(finding).min(1),
    callEdges: z.array(callEdge).min(1),
  })
  .strict()
  .superRefine((x, ctx) => {
    const ids = [...x.findings.map((f) => f.id), ...x.callEdges.map((e) => e.id)];
    const dup = ids.find((id, i) => ids.indexOf(id) !== i);
    if (dup !== undefined) ctx.addIssue({ code: "custom", message: `duplicate id ${dup}` });
  });

export type Expected = z.infer<typeof ExpectedSchema>;

export const CORPUS_DIR = join(import.meta.dir, "corpus");

/** Parses corpus/expected.json and checks that every referenced line exists in its file. */
export function loadExpected(corpus = CORPUS_DIR): Expected {
  const expected = ExpectedSchema.parse(JSON.parse(readFileSync(join(corpus, "expected.json"), "utf8")));
  const lineCounts = new Map<string, number>();
  const assertLine = (file: string, line: number, id: string) => {
    const path = join(corpus, file);
    if (!existsSync(path)) throw new Error(`${id}: missing file ${file}`);
    const count = lineCounts.get(file) ?? readFileSync(path, "utf8").split("\n").length;
    lineCounts.set(file, count);
    if (line > count) throw new Error(`${id}: ${file} has ${count} lines, not ${line}`);
  };
  for (const f of expected.findings) {
    assertLine(f.file, f.line, f.id);
    for (const a of f.alsoAccept ?? []) assertLine(a.file, a.line, f.id);
  }
  for (const e of expected.callEdges) {
    assertLine(e.caller.file, e.caller.line, e.id);
    assertLine(e.callee.file, e.callee.line, e.id);
    if (e.callLine !== null) assertLine(e.caller.file, e.callLine, e.id);
  }
  return expected;
}

if (import.meta.main) {
  const expected = loadExpected(process.argv[2] ?? CORPUS_DIR);
  console.log(`expected.json ok: ${expected.findings.length} findings, ${expected.callEdges.length} call edges`);
}
