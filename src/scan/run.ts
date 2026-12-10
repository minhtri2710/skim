import type { FindingFact } from "../model.ts";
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
 * scanner, so no finding field holds more than the first 4 characters of a secret.
 */
export function scanFindings(ws: Workspace): FindingFact[] {
  const { secrets, iac } = ws.config;
  if (!secrets.enabled && !iac.enabled) return [];
  const allow = secrets.allow.map((r) => new RegExp(r));
  const files = workspaceFiles(ws);
  const hits: ScanHit[] = [];
  if (secrets.enabled) for (const f of trackedEnvFiles(ws, files.filter(isEnvFile))) hits.push(envFileHit(f, secrets.severity));
  for (const file of files) {
    const text = readText(ws, file);
    if (text === null) continue;
    if (secrets.enabled) hits.push(...scanSecrets(file, text, { severity: secrets.severity, allow }));
    if (!iac.enabled) continue;
    if (isDockerfile(file)) hits.push(...scanDockerfile(file, text));
    else if (isComposeFile(file)) hits.push(...scanCompose(file, text));
    else if (isYaml(file)) hits.push(...scanKubernetes(file, text));
    else if (file.endsWith(".tf")) hits.push(...scanTerraform(file, text));
  }
  return hits.map(hitToFinding);
}
