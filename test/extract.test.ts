import { mkdtempSync, rmSync, writeFileSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import type { EdgeFact } from "../src/model.ts";
import { CallExtractor } from "../src/extract/calls.ts";
import { ManifestIndex } from "../src/extract/manifests.ts";
import { ModuleResolver } from "../src/extract/modules.ts";
import { SymbolTable } from "../src/extract/symbols.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";
import { projectAt } from "./helpers.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "app");

function extract(root: string) {
  const project = projectAt(root);
  const symbols = new SymbolTable(project);
  const ws = loadWorkspace(root);
  const modules = new ModuleResolver(project, new ManifestIndex(ws), ws.config.exoticRequireStrings);
  const calls = new CallExtractor(project, symbols);
  const out = project.files.map((file) => ({
    file,
    symbols: symbols.forFile(file).symbols,
    modules: modules.forFile(file),
    edges: calls.forFile(file).edges,
  }));
  return { project, out };
}

const run1 = extract(FIXTURE);
const edges: EdgeFact[] = run1.out.flatMap((f) => [...f.modules.edges, ...f.edges]);
const has = (fromId: string, toId: string, kind: EdgeFact["kind"]) =>
  edges.some((e) => e.fromId === fromId && e.toId === toId && e.kind === kind);

describe("extract on the fixture", () => {
  test("wrapper calls resolve to the external declaration through @types and bundled typings", () => {
    expect(has("src/db.ts#saveOrder", "ext:prisma-lite#Delegate.create", "calls")).toBe(true);
    const query = edges.find((e) => e.toId === "ext:pg#Pool.query");
    expect(query?.fromId).toBe("src/consumers/payment.ts#startPaymentConsumer.callback@8");
    expect(query?.provenance.detail).toBe("node_modules/@types/pg/index.d.ts");
    expect(has("src/clients/notify.ts#HttpNotifier.notify", "ext:global#fetch", "calls")).toBe(true);
  });

  test("route handler callbacks call project functions", () => {
    const handler = "src/routes/orders.ts#callback@9";
    expect(run1.out.flatMap((f) => f.symbols).find((s) => s.id === handler)?.kind).toBe("route-handler");
    expect(has(handler, "src/db.ts#saveOrder", "calls")).toBe(true);
    expect(has(handler, "src/domain/pricing.ts#totalCents", "calls")).toBe(true);
  });

  test("interface method calls target the interface member, and implementations override it", () => {
    const member = run1.out.flatMap((f) => f.symbols).find((s) => s.id === "src/clients/notify.ts#Notifier.notify");
    expect(member).toMatchObject({ kind: "method", exported: true, signature: "(customerId: string, text: string) => Promise<void>" });
    expect(has("src/routes/orders.ts#callback@9", "src/clients/notify.ts#Notifier.notify", "calls")).toBe(true);
    expect(has("src/clients/notify.ts#HttpNotifier.notify", "src/clients/notify.ts#Notifier.notify", "overrides")).toBe(true);
  });

  test("import edges include the util cycle and external packages", () => {
    expect(has("src/util/money.ts#<module>", "src/util/format.ts#<module>", "imports")).toBe(true);
    expect(has("src/util/format.ts#<module>", "src/util/money.ts#<module>", "imports")).toBe(true);
    expect(has("src/db.ts#<module>", "ext:pg#<module>", "imports")).toBe(true);
    expect(run1.out.find((f) => f.file === "src/db.ts")?.modules.externals).toEqual(["pg", "prisma-lite"]);
  });

  test("handlers passed by reference get a references edge", () => {
    expect(has("src/routes/webhooks.ts#<module>", "src/routes/webhooks.ts#handleRefund", "references")).toBe(true);
  });

  test("ids, signatures and edges are identical across two runs", () => {
    const run2 = extract(FIXTURE);
    expect(JSON.stringify(run2.out)).toBe(JSON.stringify(run1.out));
    expect(run1.project.files).toEqual([...run1.project.files].sort());
  });
});

describe("tsconfig ownership", () => {
  const dir = mkdtempSync(join(tmpdir(), "skim-owner-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  const write = (rel: string, text: string) => {
    mkdirSync(dirname(join(dir, rel)), { recursive: true });
    writeFileSync(join(dir, rel), text);
  };
  // the root config includes everything; the sample's own config maps @lib to a different path
  write("tsconfig.json", JSON.stringify({ compilerOptions: { strict: true, types: [], baseUrl: ".", paths: { "@lib": ["./missing"] } } }));
  write("sample/tsconfig.json", JSON.stringify({ compilerOptions: { strict: true, types: [], baseUrl: ".", paths: { "@lib": ["../lib/index.ts"] } } }));
  write("lib/index.ts", "export const x = 1;\n");
  write("sample/main.ts", 'import { x } from "@lib";\nexport const y = x;\n');

  test("a file belongs to the config in its nearest directory, as in tsserver", () => {
    const main = extract(dir).out.find((f) => f.file === "sample/main.ts")!;
    expect(main.modules.edges.map((e) => e.toId)).toEqual(["lib/index.ts#<module>"]);
  });
});

describe("solution tsconfig", () => {
  const dir = mkdtempSync(join(tmpdir(), "skim-solution-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  const write = (rel: string, text: string) => {
    mkdirSync(dirname(join(dir, rel)), { recursive: true });
    writeFileSync(join(dir, rel), text);
  };
  // the root config lists no files and names its projects only through references (Nx, tsc --init for composite)
  write("tsconfig.json", JSON.stringify({ files: [], include: [], references: [{ path: "./tsconfig.app.json" }, { path: "./packages/lib" }] }));
  write("tsconfig.app.json", JSON.stringify({ compilerOptions: { module: "commonjs", types: [] }, include: ["src/**/*.ts"], references: [{ path: "./tsconfig.json" }] }));
  write("packages/lib/tsconfig.json", JSON.stringify({ compilerOptions: { composite: true, types: [] }, include: ["*.ts"] }));
  write("packages/lib/util.ts", "export const one = 1;\n");
  write("src/a.ts", "export function a(): number { return 1; }\n");
  write("src/main.ts", 'import { a } from "./a";\nconsole.log(a());\n');

  test("the projects it references are indexed, following references transitively and through cycles", () => {
    const { project, out } = extract(dir);
    expect(project.files).toEqual(["packages/lib/util.ts", "src/a.ts", "src/main.ts"]);
    expect(out.find((f) => f.file === "src/main.ts")!.edges.map((e) => e.toId)).toContain("src/a.ts#a");
  });
});

describe("extract naming and dispatch", () => {
  const dir = mkdtempSync(join(tmpdir(), "skim-extract-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  const write = (rel: string, text: string) => {
    mkdirSync(dirname(join(dir, rel)), { recursive: true });
    writeFileSync(join(dir, rel), text);
  };
  write("tsconfig.json", JSON.stringify({ compilerOptions: { strict: true, target: "ES2022", module: "ESNext", moduleResolution: "Bundler", types: [] }, include: ["src"] }));
  write(
    "src/a.ts",
    `export abstract class Store { abstract put(k: string): void; }
export class MemStore extends Store { put(k: string): void { void k; } }
class Base { put(k: string): void { void k; } }
export class Child extends Base {}
export const api = {
  run(s: Store) {
    function inner() { s.put("x"); }
    inner();
  },
  nested: { go: () => new MemStore().put("y") },
};
export default function () { new Child().put("z"); }
`,
  );
  const { out } = extract(dir);
  const ids = out.flatMap((f) => f.symbols.map((s) => s.id));
  const callEdges = out.flatMap((f) => f.edges);

  test("qualified names for classes, object literal methods and nested functions", () => {
    expect(ids).toEqual(
      expect.arrayContaining([
        "src/a.ts#MemStore.put",
        "src/a.ts#api.run",
        "src/a.ts#api.run.inner",
        "src/a.ts#api.nested.go",
        "src/a.ts#default",
      ]),
    );
  });

  test("abstract method calls target the abstract member; subclasses override it; inherited methods resolve to the base", () => {
    const from = (id: string) => callEdges.filter((e) => e.fromId === id).map((e) => e.toId);
    expect(from("src/a.ts#api.run.inner")).toContain("src/a.ts#Store.put");
    expect(callEdges.some((e) => e.fromId === "src/a.ts#MemStore.put" && e.toId === "src/a.ts#Store.put" && e.kind === "overrides")).toBe(true);
    expect(from("src/a.ts#api.run")).toContain("src/a.ts#api.run.inner");
    expect(from("src/a.ts#default")).toContain("src/a.ts#Base.put");
  });
});

describe("components and base classes", () => {
  const dir = mkdtempSync(join(tmpdir(), "skim-extract-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  const write = (rel: string, text: string) => {
    mkdirSync(dirname(join(dir, rel)), { recursive: true });
    writeFileSync(join(dir, rel), text);
  };
  write("tsconfig.json", JSON.stringify({ compilerOptions: { strict: true, target: "ES2022", module: "ESNext", moduleResolution: "Bundler", jsx: "preserve", types: [] }, include: ["src"] }));
  write("src/hoc.ts", "export function observer<T>(c: T): T { return c; }\n");
  write("src/Publish.tsx", 'import { observer } from "./hoc";\nfunction Publish(): unknown { return null; }\nexport default observer(observer(Publish));\n');
  write("src/Page.tsx", 'import Publish from "./Publish";\nexport function Page(): unknown { return <Publish />; }\n');
  write(
    "src/task.ts",
    `export abstract class Task {
  run(): Promise<unknown> { return this.perform(this.options); }
  abstract perform(o: number): Promise<unknown>;
  get options(): number { return 0; }
}
export class Upload extends Task {
  async perform(o: number): Promise<unknown> { return o; }
  get options(): number { return 1; }
}
`,
  );
  const { out } = extract(dir);
  const all = out.flatMap((f) => f.edges);

  test("rendering a default export wrapped in higher-order calls references the wrapped component", () => {
    expect(all.some((e) => e.fromId === "src/Page.tsx#Page" && e.toId === "src/Publish.tsx#Publish" && e.kind === "references")).toBe(true);
  });

  test("reading a getter calls it", () => {
    expect(all.some((e) => e.fromId === "src/task.ts#Task.run" && e.toId === "src/task.ts#Task.options" && e.kind === "calls")).toBe(true);
    expect(all.some((e) => e.fromId === "src/task.ts#Upload.options" && e.toId === "src/task.ts#Task.options" && e.kind === "overrides")).toBe(true);
  });

  test("this.method() in a base class targets its abstract member, which the subclass method overrides", () => {
    expect(out.flatMap((f) => f.symbols).find((s) => s.id === "src/task.ts#Task.perform")?.kind).toBe("method");
    expect(all.some((e) => e.fromId === "src/task.ts#Task.run" && e.toId === "src/task.ts#Task.perform" && e.kind === "calls")).toBe(true);
    expect(all.some((e) => e.fromId === "src/task.ts#Upload.perform" && e.toId === "src/task.ts#Task.perform" && e.kind === "overrides")).toBe(true);
  });
});
