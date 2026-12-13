import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { TARGETS, type Target } from "../src/install/targets.ts";
import { removeTable, setTable, TomlEditError } from "../src/install/toml.ts";

const CLI = join(import.meta.dir, "..", "src", "cli.ts");
const tmps: string[] = [];

afterEach(() => {
  for (const d of tmps.splice(0)) rmSync(d, { recursive: true, force: true });
});

function env(): { home: string; root: string; run: (...args: string[]) => { code: number; out: string } } {
  const base = mkdtempSync(join(tmpdir(), "skim-install-"));
  tmps.push(base);
  const home = join(base, "home");
  const root = join(base, "project");
  mkdirSync(home);
  mkdirSync(root);
  const run = (...args: string[]) => {
    const r = Bun.spawnSync(["bun", CLI, ...args, "--root", root], {
      cwd: root,
      stdout: "pipe",
      stderr: "pipe",
      env: { PATH: process.env.PATH ?? "", HOME: home },
    });
    return { code: r.exitCode ?? -1, out: r.stdout.toString() + r.stderr.toString() };
  };
  return { home, root, run };
}

/** The config file of a target, as documented (see src/install/targets.ts). */
function configFile(t: Target, home: string, root: string, global: boolean): string {
  const files: Record<Target, [string, string]> = {
    "claude-code": [join(root, ".mcp.json"), join(home, ".claude.json")],
    cursor: [join(root, ".cursor", "mcp.json"), join(home, ".cursor", "mcp.json")],
    gemini: [join(root, ".gemini", "settings.json"), join(home, ".gemini", "settings.json")],
    codex: [join(root, ".codex", "config.toml"), join(home, ".codex", "config.toml")],
    copilot: [join(root, ".mcp.json"), join(home, ".copilot", "mcp-config.json")],
    devin: [join(root, ".devin", "mcp_config.json"), join(home, ".config", "devin", "mcp_config.json")],
    opencode: [join(root, "opencode.json"), join(home, ".config", "opencode", "opencode.json")],
  };
  return files[t][global ? 1 : 0];
}

/** An existing config with other settings, in each target's format. */
function existing(t: Target): string {
  if (t === "codex") return '# my codex config\nmodel = "o5"\n\n[mcp_servers.other]\ncommand = "other"\nargs = ["--x"]  # keep\n\n[profiles.fast]\nmodel = "mini"\n';
  if (t === "opencode") return '{\n    "$schema": "https://opencode.ai/config.json",\n    "theme": "dark",\n    "mcp": {\n        "servers": {\n            "other": { "type": "local", "command": ["other"] }\n        }\n    }\n}\n';
  return '{\n  "theme": "dark",\n  "mcpServers": {\n    "other": {"command": "other", "args": []}\n  },\n  "zeta": [1, 2]\n}\n';
}

function write(file: string, text: string): void {
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, text);
}

function skimEntry(t: Target, text: string): unknown {
  if (t === "codex") return /\[mcp_servers\.skim\]\ncommand = "([^"]+)"\nargs = \[(.*)\]/.exec(text);
  const json = JSON.parse(text);
  return t === "opencode" ? json.mcp?.servers?.skim : json.mcpServers?.skim;
}

describe("skim install", () => {
  for (const t of TARGETS) {
    for (const global of [false, true]) {
      test(`${t} ${global ? "global" : "project"}: idempotent, keeps other settings, uninstall restores the file`, () => {
        const { home, root, run } = env();
        const file = configFile(t, home, root, global);
        const original = existing(t);
        write(file, original);
        const flags = ["--target", t, ...(global ? ["--global"] : [])];

        expect(run("install", ...flags, "--dry-run").code).toBe(0);
        expect(readFileSync(file, "utf8")).toBe(original);
        expect(existsSync(`${file}.skim-bak`)).toBe(false);

        expect(run("install", ...flags).code).toBe(0);
        const once = readFileSync(file, "utf8");
        expect(run("install", ...flags).code).toBe(0);
        expect(readFileSync(file, "utf8")).toBe(once);
        expect(readFileSync(`${file}.skim-bak`, "utf8")).toBe(original);

        const entry = skimEntry(t, once);
        expect(entry).toBeTruthy();
        const rendered = JSON.stringify(entry);
        expect(rendered).toContain(join(import.meta.dir, "..", "src", "cli.ts").replaceAll("\\", "\\\\"));
        expect(rendered).toContain(root);
        if (t === "opencode") expect(entry).toMatchObject({ type: "local", command: [process.execPath, expect.any(String), "mcp", "--root", root] });
        else if (t !== "codex") expect(entry).toEqual({ command: process.execPath, args: [expect.any(String), "mcp", "--root", root] });
        // every other byte survives: the edit only inserted skim's entry
        if (t === "codex") expect(removeTable(once, "mcp_servers.skim")).toBe(original);

        expect(run("uninstall", ...flags).code).toBe(0);
        expect(readFileSync(file, "utf8")).toBe(original);
        expect(run("uninstall", ...flags).code).toBe(0);
        expect(readFileSync(file, "utf8")).toBe(original);
      });
    }
  }

  test("creates missing files and deletes them again on uninstall", () => {
    const { home, root, run } = env();
    expect(run("install", "--target", "devin,codex,opencode").code).toBe(0);
    for (const t of ["devin", "codex", "opencode"] as const) expect(existsSync(configFile(t, home, root, false))).toBe(true);
    expect(readFileSync(configFile("codex", home, root, false), "utf8")).toMatch(/^\[mcp_servers\.skim\]\ncommand = /);
    expect(run("uninstall", "--target", "devin,codex,opencode").code).toBe(0);
    for (const t of ["devin", "codex", "opencode"] as const) expect(existsSync(configFile(t, home, root, false))).toBe(false);
  });

  test("claude-code and copilot share .mcp.json and edit it once", () => {
    const { root, run } = env();
    const r = run("install", "--target", "claude-code,copilot");
    expect(r.code).toBe(0);
    expect(r.out).toContain("[claude-code, copilot]");
    expect(Object.keys(JSON.parse(readFileSync(join(root, ".mcp.json"), "utf8")).mcpServers)).toEqual(["skim"]);
  });

  test("a JSONC file with comments is refused, left untouched, and the snippet is printed", () => {
    const { root, run } = env();
    const text = '{\n  // my servers\n  "mcp": {}\n}\n';
    write(join(root, "opencode.jsonc"), text);
    const r = run("install", "--target", "opencode");
    expect(r.code).toBe(1);
    expect(r.out).toContain("refused");
    expect(r.out).toContain('"servers"');
    expect(readFileSync(join(root, "opencode.jsonc"), "utf8")).toBe(text);
    expect(existsSync(join(root, "opencode.jsonc.skim-bak"))).toBe(false);
    expect(existsSync(join(root, "opencode.json"))).toBe(false);
  });

  test("an existing opencode.jsonc without comments is edited instead of creating opencode.json", () => {
    const { root, run } = env();
    write(join(root, "opencode.jsonc"), '{"theme": "dark"}\n');
    expect(run("install", "--target", "opencode").code).toBe(0);
    expect(JSON.parse(readFileSync(join(root, "opencode.jsonc"), "utf8")).mcp.servers.skim.type).toBe("local");
    expect(existsSync(join(root, "opencode.json"))).toBe(false);
  });

  test("an existing .skim-bak is never overwritten", () => {
    const { root, run } = env();
    write(join(root, ".mcp.json"), '{"mcpServers": {}}\n');
    write(join(root, ".mcp.json.skim-bak"), "older backup\n");
    expect(run("install", "--target", "claude-code").code).toBe(0);
    expect(readFileSync(join(root, ".mcp.json.skim-bak"), "utf8")).toBe("older backup\n");
  });

  test("codex refuses an inline table or an array of tables", () => {
    const { root, run } = env();
    for (const text of ['mcp_servers = { skim = { command = "x" } }\n', '[[mcp_servers.skim]]\ncommand = "x"\n', '[mcp_servers]\nskim.command = "x"\n']) {
      write(join(root, ".codex", "config.toml"), text);
      const r = run("install", "--target", "codex");
      expect(r.code).toBe(1);
      expect(r.out).toContain("[mcp_servers.skim]");
      expect(readFileSync(join(root, ".codex", "config.toml"), "utf8")).toBe(text);
    }
  });

  test("adds a usage line between markers to existing AGENTS.md and CLAUDE.md only", () => {
    const { root, run } = env();
    write(join(root, "AGENTS.md"), "# Agents\n\nBe nice.\n");
    expect(run("install", "--target", "cursor").code).toBe(0);
    const agents = readFileSync(join(root, "AGENTS.md"), "utf8");
    expect(agents).toMatch(/^# Agents\n\nBe nice\.\n\n<!-- skim -->\n.*skim.*\n<!-- \/skim -->\n$/);
    expect(agents).toContain("call skim_explore first");
    expect(existsSync(join(root, "CLAUDE.md"))).toBe(false);
    expect(run("install", "--target", "cursor").code).toBe(0);
    expect(readFileSync(join(root, "AGENTS.md"), "utf8")).toBe(agents);
    expect(run("uninstall", "--target", "cursor").code).toBe(0);
    expect(readFileSync(join(root, "AGENTS.md"), "utf8")).toBe("# Agents\n\nBe nice.\n");
  });

  test("without --target installs for detected agents, else claude-code", () => {
    const a = env();
    mkdirSync(join(a.home, ".gemini"));
    mkdirSync(join(a.root, ".cursor"));
    expect(a.run("install").code).toBe(0);
    expect(existsSync(join(a.root, ".gemini", "settings.json"))).toBe(true);
    expect(existsSync(join(a.root, ".cursor", "mcp.json"))).toBe(true);
    expect(existsSync(join(a.root, ".mcp.json"))).toBe(false);
    const b = env();
    expect(b.run("install").code).toBe(0);
    expect(existsSync(join(b.root, ".mcp.json"))).toBe(true);
  });
});

describe("toml table editor", () => {
  const text = 'a = 1\n\n[mcp_servers.skim]\ncommand = "old"\n\n[mcp_servers.skim.env]\nX = "1"\n\n[z]\nb = """\n[mcp_servers.skim]\n"""\n';
  test("replaces the table with its subtables and keeps a multi-line string that looks like a header", () => {
    expect(setTable(text, "mcp_servers.skim", 'command = "new"\n')).toBe('a = 1\n\n[mcp_servers.skim]\ncommand = "new"\n\n[z]\nb = """\n[mcp_servers.skim]\n"""\n');
    expect(removeTable(text, "mcp_servers.skim")).toBe('a = 1\n\n[z]\nb = """\n[mcp_servers.skim]\n"""\n');
  });
  test("refuses a dotted key in a parent table", () => {
    expect(() => setTable('[mcp_servers]\nskim = { command = "x" }\n', "mcp_servers.skim", "")).toThrow(TomlEditError);
  });
});
