import { cpSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { repoMap } from "../src/nav/map.ts";
import { Session } from "../src/ops.ts";
import { estimateTokens, renderText } from "../src/output/packet.ts";
import { openDatabase } from "../src/store/db.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "app");
const GIT_ENV = { ...process.env, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" };
const tmps: string[] = [];
afterAll(() => {
  for (const d of tmps) rmSync(d, { recursive: true, force: true });
});

async function session(root = FIXTURE): Promise<Session> {
  const s = new Session(root, openDatabase(":memory:"));
  await s.refresh();
  return s;
}

const IMPORTERS_OF_DB = ["src/consumers/payment.ts", "src/routes/orders.ts", "src/routes/webhooks.ts", "src/ui/view.ts"];

describe("skim map", () => {
  test("focus on src/db.ts ranks it first, then the files that use it", async () => {
    const p = repoMap(await session(), "src/db.ts", 4000);
    const files = p.data.files.map((f) => f.file);
    expect(p.data.personalization).toBe("focus");
    expect(files[0]).toBe("src/db.ts");
    expect(files.slice(1, 5).sort()).toEqual(IMPORTERS_OF_DB);
    expect(p.data.omitted).toBe(0);
    expect(p.data.files[0]!.symbols.map((s) => s.target).sort()).toEqual(["src/db.ts:findOrder", "src/db.ts:pool", "src/db.ts:prisma", "src/db.ts:saveOrder"]);
  });

  test("a symbol focus puts that symbol first in its file", async () => {
    const p = repoMap(await session(), "src/db.ts:findOrder", 4000);
    expect(p.data.files[0]!.symbols[0]!.target).toBe("src/db.ts:findOrder");
  });

  test("the map stays within the budget on both surfaces and says what it left out", async () => {
    const s = await session();
    for (const budget of [120, 250, 400]) {
      const p = repoMap(s, "src/db.ts", budget);
      expect(estimateTokens(renderText(p, "cli"))).toBeLessThanOrEqual(budget);
      expect(estimateTokens(renderText(p, "mcp"))).toBeLessThanOrEqual(budget);
      expect(p.data.omitted).toBeGreaterThan(0);
      expect(p.caveats.some((c) => c.startsWith(`${p.data.omitted} lower-ranked files left out`))).toBe(true);
    }
    expect(repoMap(s, "src/db.ts", 250).data.files.length).toBeGreaterThan(repoMap(s, "src/db.ts", 120).data.files.length);
  });

  test("two runs are identical", async () => {
    const a = repoMap(await session(), "src/db.ts", 600);
    const b = repoMap(await session(), "src/db.ts", 600);
    expect(renderText(b, "cli")).toBe(renderText(a, "cli"));
    expect(b.data).toEqual(a.data);
  });

  test("without a focus the working-tree changes personalize the ranking", async () => {
    const root = mkdtempSync(join(tmpdir(), "skim-map-"));
    tmps.push(root);
    cpSync(FIXTURE, root, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
    const git = (...args: string[]) => {
      const r = Bun.spawnSync(["git", "-c", "user.email=t@t", "-c", "user.name=t", ...args], { cwd: root, env: GIT_ENV, stderr: "pipe" });
      if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr.toString()}`);
    };
    git("init", "-q");
    git("add", "-A");
    git("commit", "-qm", "base");
    const clean = repoMap(await session(root), undefined, 4000);
    expect(clean.data.personalization).toBe("none");
    writeFileSync(join(root, "src/domain/pricing.ts"), `// edited\n${await Bun.file(join(root, "src/domain/pricing.ts")).text()}`);
    const changed = repoMap(await session(root), undefined, 4000);
    expect(changed.data.personalization).toBe("changed");
    expect(changed.data.files[0]!.file).toBe("src/domain/pricing.ts");
  });

  test("an unknown focus file fails with a target error", async () => {
    expect(() => repoMap(FIXTURE_SESSION, "src/nope.ts", 500)).toThrow(/not an indexed source file/);
  });
});

const FIXTURE_SESSION = await session();
