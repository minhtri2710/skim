import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { Session } from "../src/ops.ts";
import { refs, type RefHit } from "../src/refs/refs.ts";
import { openDatabase } from "../src/store/db.ts";

const tmps: string[] = [];
afterAll(() => {
  for (const d of tmps) rmSync(d, { recursive: true, force: true });
});

function workspace(files: Record<string, string>): string {
  const root = mkdtempSync(join(tmpdir(), "skim-refs-"));
  tmps.push(root);
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(join(root, path, ".."), { recursive: true });
    writeFileSync(join(root, path), text);
  }
  cpSync(join(import.meta.dir, "fixtures", "app", "tsconfig.json"), join(root, "tsconfig.json"));
  return root;
}

async function session(root: string): Promise<Session> {
  const s = new Session(root, openDatabase(":memory:"));
  await s.refresh();
  return s;
}

const at = (h: RefHit) => `${h.kind} ${h.file}:${h.line}:${h.col} ${h.from}`;

describe("skim refs", () => {
  test("a TS interface: type usages in other files, its import, and the re-export of a barrel", async () => {
    const root = workspace({
      "src/shape.ts": "export interface Shape {\n  area(): number;\n}\n\nexport function total(shapes: Shape[]): number {\n  return shapes.reduce((n, s) => n + s.area(), 0);\n}\n",
      "src/index.ts": 'export { Shape, total } from "./shape";\n',
      "src/draw.ts": 'import type { Shape } from "./index";\n\nexport function draw(s: Shape): string {\n  return String(s.area());\n}\n',
    });
    const s = await session(root);
    const p = await refs(s, "src/shape.ts:Shape", "all");
    expect(p.data.refs.map(at)).toEqual([
      "import src/draw.ts:1:15 src/draw.ts:<module>",
      "type src/draw.ts:3:25 src/draw.ts:draw",
      "import src/index.ts:1:10 src/index.ts:<module>",
      "type src/shape.ts:5:31 src/shape.ts:total",
    ]);
    expect(p.data.counts).toEqual({ call: 0, read: 0, write: 0, type: 2, import: 2 });
    expect((await refs(s, "src/shape.ts:Shape", "import")).data.refs.map((h) => h.file)).toEqual(["src/draw.ts", "src/index.ts"]);
  });

  test("a Java field: the constructor writes it, a method reads it", async () => {
    const s = await session(join(import.meta.dir, "fixtures", "typed"));
    const p = await refs(s, "java/src/main/java/com/typed/Ledger.java:Ledger.store", "all");
    expect(p.data.refs.map((h) => [h.kind, h.line, h.from, h.source, h.confidence])).toEqual([
      ["write", 10, "java/src/main/java/com/typed/Ledger.java:Ledger.Ledger", "scope", 0.85],
      ["read", 15, "java/src/main/java/com/typed/Ledger.java:Ledger.record", "scope", 0.85],
    ]);
    expect((await refs(s, "java/src/main/java/com/typed/Ledger.java:Ledger.store", "write")).data.refs).toHaveLength(1);
  });

  test("an implementation is referenced by calls through the interface member it implements", async () => {
    const s = await session(join(import.meta.dir, "fixtures", "typed"));
    const p = await refs(s, "py/svc/notify.py:Email.send", "call");
    expect(p.data.refs.map((h) => [h.file, h.line, h.via, h.confidence])).toEqual([["py/svc/service.py", 20, "py/svc/notify.py:Notifier.send", 0.7]]);
  });
});
