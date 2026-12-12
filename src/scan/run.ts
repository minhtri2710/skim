import { sha256 } from "../model.ts";
import { CheckCache, type PhaseFindings } from "../rules/cache.ts";
import type { Store } from "../store/db.ts";
import { readText, workspaceFiles } from "../nav/files.ts";
import type { Workspace } from "../workspace/workspace.ts";
import { isComposeFile, isDockerfile, isYaml, scanCompose, scanDockerfile, scanKubernetes, scanTerraform } from "./iac.ts";
import { hitToFinding, type ScanHit } from "./scan.ts";
import { envFileHit, isEnvFile, scanSecrets } from "./secrets.ts";

/** Env files tracked by git in the project directories (an untracked .env is the intended setup). */
function trackedEnvFiles(ws: Workspace, candidates: readonly string[]): Set<string> {
  const out = new Set<string>();
  for (const p of ws.projects) {
    const own = candidates.filter((f) => ws.projectOf(f) === p).map((f) => f.slice(p.prefix.length));
    if (own.length === 0) continue;
    const r = Bun.spawnSync(["git", "ls-files", "-z", "--", ...own], { cwd: p.root, stdout: "pipe", stderr: "pipe" });
    if (r.exitCode !== 0) continue; // not a git repository: nothing is committed
    for (const f of r.stdout.toString().split("\0")) if (f !== "") out.add(p.prefix + f);
  }
  return out;
}

/**
 * Secret and IaC findings over every discovered file (the workspace excludes apply). Values are redacted at the
 * scanner, so no finding field holds more than the first 4 characters of a secret. A file's findings depend on its
 * text only: they are cached under its content hash (the index's for indexed files, else hashed here), so only new
 * or changed files are scanned. Tracked env files are checked every run (git state, not text).
 */
export function scanFindings(ws: Workspace, store: Store): PhaseFindings {
  const { secrets, iac } = ws.config;
  if (!secrets.enabled && !iac.enabled) return { findings: [], analyzed: [] };
  const allow = secrets.allow.map((r) => new RegExp(r));
  const files = workspaceFiles(ws);
  const indexed = new Map(store.listFiles().map((f) => [f.path, f.contentHash]));
  const cache = new CheckCache<ScanHit>(store, "scan", [secrets, iac]);
  const hits: ScanHit[] = [];
  if (secrets.enabled) for (const f of trackedEnvFiles(ws, files.filter(isEnvFile))) hits.push(envFileHit(f, secrets.severity));
  for (const file of files) {
    let text: string | null | undefined;
    let hash = indexed.get(file);
    if (hash === undefined) {
      text = readText(ws, file);
      hash = text === null ? "" : sha256(text);
    }
    const cached = cache.get(file, hash);
    if (cached) {
      hits.push(...cached);
      continue;
    }
    if (text === undefined) text = readText(ws, file);
    const found: ScanHit[] = [];
    if (text !== null) {
      if (secrets.enabled) found.push(...scanSecrets(file, text, { severity: secrets.severity, allow }));
      if (iac.enabled) {
        if (isDockerfile(file)) found.push(...scanDockerfile(file, text));
        else if (isComposeFile(file)) found.push(...scanCompose(file, text));
        else if (isYaml(file)) found.push(...scanKubernetes(file, text));
        else if (file.endsWith(".tf")) found.push(...scanTerraform(file, text));
      }
    }
    cache.set(file, hash, found);
    hits.push(...found);
  }
  cache.save();
  return { findings: hits.map(hitToFinding), analyzed: cache.analyzed };
}
