import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { check, Session } from "../src/ops.ts";
import { reportData, type ReportData } from "../src/report/data.ts";
import { layeredLayout, viewGraph } from "../src/report/layout.ts";
import { MODULE_CAP, renderReport } from "../src/report/render.ts";
import { openDatabase } from "../src/store/db.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "workspace");
const APP = join(import.meta.dir, "fixtures", "app");
const CLI = join(import.meta.dir, "..", "src", "cli.ts");
const GIT_ENV = { ...process.env, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" };

let root: string;

function git(args: string[]): string {
  const r = Bun.spawnSync(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", ...args], { cwd: root, env: GIT_ENV, stdout: "pipe", stderr: "pipe" });
  if (r.exitCode !== 0) throw new Error(r.stderr.toString());
  return r.stdout.toString().trim();
}

function report(...extra: string[]): string {
  const out = join(root, `report-${Math.random().toString(36).slice(2)}.html`);
  const r = Bun.spawnSync(["bun", CLI, "report", "--root", root, "--out", out, ...extra], { cwd: root, env: GIT_ENV, stdout: "pipe", stderr: "pipe" });
  if (r.exitCode !== 0) throw new Error(r.stderr.toString());
  const html = readFileSync(out, "utf8");
  rmSync(out);
  return html;
}

beforeAll(() => {
  root = mkdtempSync(join(tmpdir(), "skim-report-"));
  cpSync(FIXTURE, root, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  writeFileSync(join(root, ".gitignore"), "report-*.html\n");
  git(["init", "-q"]);
  git(["add", "-A"]);
  git(["commit", "-q", "-m", "base"]);
});

afterAll(() => {
  rmSync(root, { recursive: true, force: true });
});

describe("skim report", () => {
  test("one self-contained page with every finding id and service name, byte-identical across runs", async () => {
    const html = report();
    expect(report()).toBe(html);

    const session = new Session(root, openDatabase(":memory:"));
    await session.refresh();
    const findings = (await check(session, { hideRejected: false, all: true })).data.findings;
    expect(findings.length).toBeGreaterThan(0);
    for (const f of findings) expect(html).toContain(f.id);
    for (const s of session.store.listServices()) expect(html).toContain(`<td>${s.name}<td>`);
    session.store.close();

    // no external resource: every src or href attribute is a fragment
    const refs = [...html.matchAll(/\b(?:src|href)\s*=\s*["']?([^"'\s>]*)/gi)].map((m) => m[1]!);
    expect(refs.length).toBeGreaterThan(0);
    for (const ref of refs) expect(ref).toMatch(/^#/);
    expect(html).not.toMatch(/<link\b|@import|url\((?!#)/i);
    expect(html).toContain(`generated at commit ${git(["rev-parse", "HEAD"])}`);
    expect(html).not.toMatch(/\d{4}-\d{2}-\d{2}T\d{2}:/);
  });

  test("the default output lies in .skim, so a second run indexes the same files and writes the same page", () => {
    // a single-project root: a report written into it would be discovered as a project file
    const app = mkdtempSync(join(tmpdir(), "skim-report-app-"));
    try {
      cpSync(APP, app, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
      const run = (...cmd: string[]): string => {
        const r = Bun.spawnSync(["bun", CLI, ...cmd, "--root", app], { cwd: app, env: GIT_ENV, stdout: "pipe", stderr: "pipe" });
        if (r.exitCode !== 0) throw new Error(r.stderr.toString());
        return r.stdout.toString();
      };
      const scanned = (): number => (JSON.parse(run("index", "--json")) as { data: { scanned: number } }).data.scanned;
      const out = join(app, ".skim", "report.html");

      expect(run("report")).toBe(`wrote ${out}\n`);
      const first = readFileSync(out);
      const files = scanned();
      run("report");
      expect(scanned()).toBe(files);
      expect(readFileSync(out).equals(first)).toBe(true);
    } finally {
      rmSync(app, { recursive: true, force: true });
    }
  });

  test("--base adds the blast radius of the working tree", () => {
    const file = join(root, "orders", "src", "payments.ts");
    const before = readFileSync(file, "utf8");
    // renaming an exported function that performs an effect: WATCH
    writeFileSync(file, before.replace("export async function refund", "export async function refundPayment"));
    try {
      const html = report("--base", "HEAD");
      expect(html).toContain('id="blast"');
      expect(html).toMatch(/Blast radius [0-9a-f]{12}\.\.working tree: WATCH<\/h2>/);
      expect(html).toContain("<code>orders/src/payments.ts:refundPayment</code>");
      expect(report()).not.toContain('id="blast"');
    } finally {
      writeFileSync(file, before);
    }
  });

  test("text is HTML-escaped and the embedded JSON cannot close its script element", async () => {
    const session = new Session(root, openDatabase(":memory:"));
    await session.refresh();
    const data: ReportData = await reportData(session, undefined);
    session.store.close();
    const evil = "</script><img src=x onerror=alert(1)>";
    data.findings[0] = { ...data.findings[0]!, message: evil, owners: [evil] };
    data.services[0] = { ...data.services[0]!, name: evil };
    const html = renderReport(data);
    expect(html).not.toContain("<img");
    expect(html.split("</script>").length - 1).toBe(2);
    expect(html).toContain("&lt;/script&gt;&lt;img src=x onerror=alert(1)&gt;");
    const json = /<script type="application\/json" id="skim-data">([^]*?)<\/script>/.exec(html)![1]!;
    expect(json).not.toContain("<");
    expect((JSON.parse(json) as ReportData).findings[0]!.message).toBe(evil);
  });
});

describe("report graph layout", () => {
  const big = {
    nodes: Array.from({ length: MODULE_CAP + 50 }, (_, i) => ({ id: `m${String(i).padStart(3, "0")}.ts`, label: `m${i}.ts` })),
    edges: Array.from({ length: MODULE_CAP + 49 }, (_, i) => ({ from: `m${String(i).padStart(3, "0")}.ts`, to: `m${String(i + 1).padStart(3, "0")}.ts` })),
  };

  test(`caps the module graph at ${MODULE_CAP} nodes with a focus note, and focus keeps the neighborhood`, () => {
    const all = viewGraph(big, null, 2, MODULE_CAP);
    expect(all.nodes.length).toBe(MODULE_CAP);
    expect(all.total).toBe(MODULE_CAP + 50);
    const near = viewGraph(big, "m100.ts", 2, MODULE_CAP);
    expect(near.nodes.map((n) => n.id)).toEqual(["m098.ts", "m099.ts", "m100.ts", "m101.ts", "m102.ts"]);
    const data = { commit: null, projects: [], services: [], links: [], modules: big, findings: [], entryPoints: [], blast: null } satisfies ReportData;
    expect(renderReport(data)).toContain(`showing the ${MODULE_CAP} best-connected of ${MODULE_CAP + 50} modules; focus to see more`);
  });

  test("layers follow the edges, cycles are drawn as back edges, and the layout is deterministic", () => {
    const g = { nodes: ["a", "b", "c", "d"].map((id) => ({ id, label: id })), edges: [{ from: "a", to: "b" }, { from: "b", to: "c" }, { from: "c", to: "a" }, { from: "a", to: "d" }] };
    const l = layeredLayout(g);
    const x = Object.fromEntries(l.nodes.map((n) => [n.id, n.x]));
    expect(x.a! < x.b! && x.b! < x.c!).toBe(true);
    expect(l.edges.filter((e) => e.back).map((e) => `${e.from}->${e.to}`)).toEqual(["c->a"]);
    expect(JSON.stringify(layeredLayout({ nodes: [...g.nodes].reverse(), edges: [...g.edges].reverse() }))).toBe(JSON.stringify(l));
  });
});
