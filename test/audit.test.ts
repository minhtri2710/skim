import { cpSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import type { FindingFact } from "../src/model.ts";
import { audit, check, Session } from "../src/ops.ts";
import { parseLockfile } from "../src/scan/lockfiles.ts";
import { cvss3Score } from "../src/scan/osv.ts";
import { openDatabase } from "../src/store/db.ts";

const LOCKS = join(import.meta.dir, "fixtures", "locks");
const APP = join(import.meta.dir, "fixtures", "app");

describe("lockfiles", () => {
  test("each format yields pinned (ecosystem, name, version, line); links, workspaces and ranges are skipped", () => {
    const parsed = Object.fromEntries(
      readdirSync(LOCKS)
        .sort()
        .map((f) => [f, parseLockfile(f, readFileSync(join(LOCKS, f), "utf8")).map((p) => `${p.ecosystem}:${p.name}@${p.version}:${p.line}`)]),
    );
    expect(parsed).toEqual({
      "Cargo.lock": ["crates.io:smallvec@1.6.0:8"],
      "Gemfile.lock": ["RubyGems:nokogiri@1.10.0:4", "RubyGems:rack@2.0.6:6"],
      "bun.lock": ["npm:@types/node@24.0.0:9", "npm:zod@4.1.5:8"],
      "go.sum": ["Go:github.com/gin-gonic/gin@v1.6.0:1", "Go:golang.org/x/text@v0.3.0:3"],
      "package-lock.json": ["npm:@babel/core@7.20.0:18", "npm:express@4.17.1:14", "npm:qs@6.7.0:22"],
      "pnpm-lock.yaml": ["npm:@scope/pkg@2.0.0:12", "npm:minimist@1.2.5:15", "npm:react-dom@18.2.0:18"],
      "poetry.lock": ["PyPI:jinja2@2.10:2", "PyPI:markupsafe@1.1.1:10"],
      "requirements.txt": ["PyPI:Django@3.2.1:3", "PyPI:requests@2.19.0:2", "PyPI:urllib3@1.24.1:6"],
      "yarn.lock": ["npm:@babel/code-frame@7.12.13:4", "npm:lodash@4.17.15:8"],
    });
  });

  test("a malformed lockfile fails naming the file", () => {
    expect(() => parseLockfile("sub/package-lock.json", "{ nope")).toThrow("cannot parse sub/package-lock.json");
  });

  test("CVSS v3 base scores match the specification's examples", () => {
    expect(cvss3Score("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H")).toBe(9.8);
    expect(cvss3Score("CVSS:3.1/AV:N/AC:L/PR:L/UI:N/S:C/C:L/I:L/A:N")).toBe(6.4);
    expect(cvss3Score("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:L")).toBe(5.3);
    expect(cvss3Score("CVSS:2.0/AV:N")).toBeNull();
  });
});

/** OSV records served by the fake: express (CVSS, reachable), old-lib (imported by an unreached module), qs (transitive). */
const VULNS: Record<string, unknown> = {
  "GHSA-expr-0000-0001": {
    id: "GHSA-expr-0000-0001",
    summary: "Open redirect in express",
    aliases: ["CVE-0000-0001"],
    severity: [{ type: "CVSS_V3", score: "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H" }],
    affected: [{ package: { ecosystem: "npm", name: "express" }, ranges: [{ type: "SEMVER", events: [{ introduced: "0" }, { fixed: "4.20.0" }] }] }],
  },
  "GHSA-old0-0000-0002": {
    id: "GHSA-old0-0000-0002",
    summary: "Prototype pollution in old-lib",
    database_specific: { severity: "MODERATE" },
    affected: [{ package: { ecosystem: "npm", name: "old-lib" }, ranges: [{ type: "SEMVER", events: [{ introduced: "0" }] }] }],
  },
  "GHSA-qs00-0000-0003": {
    id: "GHSA-qs00-0000-0003",
    summary: "qs denial of service",
    database_specific: { severity: "LOW" },
    affected: [{ package: { ecosystem: "npm", name: "qs" }, ranges: [{ type: "SEMVER", events: [{ introduced: "6.0.0" }, { fixed: "6.7.3" }] }] }],
  },
};
const AFFECTED: Record<string, string[]> = { "express@4.17.1": ["GHSA-expr-0000-0001"], "old-lib@1.0.0": ["GHSA-old0-0000-0002"], "qs@6.7.0": ["GHSA-qs00-0000-0003"] };

const requests: { path: string; body: unknown }[] = [];
let server: ReturnType<typeof Bun.serve>;
const root = mkdtempSync(join(tmpdir(), "skim-audit-"));
const savedUrl = process.env.SKIM_OSV_URL;

beforeAll(() => {
  server = Bun.serve({
    port: 0,
    async fetch(req) {
      const path = new URL(req.url).pathname;
      if (req.method === "POST" && path === "/v1/querybatch") {
        const body = (await req.json()) as { queries: { package: { ecosystem: string; name: string }; version: string }[] };
        requests.push({ path, body });
        return Response.json({
          results: body.queries.map((q) => {
            const ids = AFFECTED[`${q.package.name}@${q.version}`] ?? [];
            return ids.length > 0 ? { vulns: ids.map((id) => ({ id, modified: "2026-01-01T00:00:00Z" })) } : {};
          }),
        });
      }
      requests.push({ path, body: null });
      const id = path.replace("/v1/vulns/", "");
      return VULNS[id] ? Response.json(VULNS[id]) : new Response("not found", { status: 404 });
    },
  });
  process.env.SKIM_OSV_URL = `http://127.0.0.1:${server.port}`;
  cpSync(APP, root, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  mkdirSync(join(root, "src", "legacy"), { recursive: true });
  // imported by a module no entry point reaches
  writeFileSync(join(root, "src", "legacy", "old.ts"), 'import { legacy } from "old-lib";\nexport const old = () => legacy;\n');
  writeFileSync(
    join(root, "package-lock.json"),
    `${JSON.stringify(
      {
        name: "app",
        lockfileVersion: 3,
        packages: {
          "": { name: "app" },
          "node_modules/express": { version: "4.17.1" },
          "node_modules/old-lib": { version: "1.0.0" },
          "node_modules/pg": { version: "8.11.0" },
          "node_modules/qs": { version: "6.7.0" },
        },
      },
      null,
      2,
    )}\n`,
  );
});

afterAll(() => {
  server.stop(true);
  if (savedUrl === undefined) delete process.env.SKIM_OSV_URL;
  else process.env.SKIM_OSV_URL = savedUrl;
  rmSync(root, { recursive: true, force: true });
});

async function session(): Promise<Session> {
  const s = new Session(root, openDatabase(":memory:"));
  await s.refresh();
  return s;
}

const summary = (fs: FindingFact[]) =>
  fs.map((f) => `${f.ruleId} ${f.severity} ${(f.evidence as { reachability: string }).reachability} ${(f.evidence as { fixed: string[] }).fixed.join(",")}`).sort();

describe("skim audit", () => {
  test("one batch for every locked package, one GET per vulnerability; severity, fixed versions and reachability", async () => {
    const p = await audit(await session(), false);
    expect(requests.filter((r) => r.path === "/v1/querybatch")).toHaveLength(1);
    const batch = requests[0]!.body as { queries: { package: { ecosystem: string; name: string }; version: string }[] };
    expect(batch.queries.map((q) => `${q.package.ecosystem}:${q.package.name}@${q.version}`)).toEqual(["npm:express@4.17.1", "npm:old-lib@1.0.0", "npm:pg@8.11.0", "npm:qs@6.7.0"]);
    expect(requests.filter((r) => r.path.startsWith("/v1/vulns/")).map((r) => r.path).sort()).toEqual(Object.keys(VULNS).map((id) => `/v1/vulns/${id}`).sort());
    expect(summary(p.data.findings)).toEqual([
      "vuln:GHSA-expr-0000-0001 error reachable 4.20.0",
      "vuln:GHSA-old0-0000-0002 warning imported ",
      "vuln:GHSA-qs00-0000-0003 note not-imported 6.7.3",
    ]);
    const express = p.data.findings.find((f) => f.ruleId === "vuln:GHSA-expr-0000-0001")!;
    expect(express.location).toEqual({ file: "package-lock.json", startLine: 8, endLine: 8 });
    expect((express.evidence as { importers: string[] }).importers).toContain("src/server.ts");
    expect(p.caveats.some((c) => c.startsWith("uses the network"))).toBe(true);
  });

  test("a second audit is served from the cache with zero requests; --refresh queries again", async () => {
    const before = requests.length;
    const cached = await audit(await session(), false);
    expect(requests.length).toBe(before);
    expect(summary(cached.data.findings)).toHaveLength(3);
    await audit(await session(), true);
    expect(requests.filter((r) => r.path === "/v1/querybatch")).toHaveLength(2);
  });

  test("check reports the cached vulnerabilities without any network request", async () => {
    const before = requests.length;
    const p = await check(await session(), { hideRejected: false, rule: "vuln" });
    expect(requests.length).toBe(before);
    expect(summary(p.data.findings)).toHaveLength(3);
  });

  test("an OSV failure fails audit naming the endpoint", async () => {
    const dead = Bun.serve({ port: 0, fetch: () => new Response("boom", { status: 500 }) });
    process.env.SKIM_OSV_URL = `http://127.0.0.1:${dead.port}`;
    try {
      await expect(audit(await session(), true)).rejects.toThrow(`OSV request to http://127.0.0.1:${dead.port}/v1/querybatch failed with HTTP 500`);
    } finally {
      dead.stop(true);
      process.env.SKIM_OSV_URL = `http://127.0.0.1:${server.port}`;
    }
  });
});
