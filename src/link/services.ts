import type { ServiceFact } from "../model.ts";
import { sortBy } from "../sort.ts";
import type { Workspace } from "../workspace/workspace.ts";

/** Files that make their directory a service of its own inside a project. */
export const SERVICE_MANIFESTS = ["package.json", "go.mod", "pyproject.toml"];

const ROOT_SERVICE = "(root)";

/**
 * Services of a workspace: each project, plus each directory inside one holding a package.json, go.mod or
 * pyproject.toml. A nested service is named by its logical directory.
 */
export function discoverServices(ws: Workspace, files: readonly string[]): ServiceFact[] {
  const present = new Set(files);
  const out = new Map<string, ServiceFact>();
  for (const p of ws.projects) {
    const manifest = SERVICE_MANIFESTS.map((m) => p.prefix + m).find((m) => present.has(m)) ?? "";
    out.set(p.prefix, { name: p.name === "" ? ROOT_SERVICE : p.name, dir: p.prefix, manifest });
  }
  for (const f of files) {
    const slash = f.lastIndexOf("/");
    if (slash < 0 || !SERVICE_MANIFESTS.includes(f.slice(slash + 1))) continue;
    const dir = f.slice(0, slash + 1);
    if (out.has(dir)) continue;
    out.set(dir, { name: dir.slice(0, -1), dir, manifest: f });
  }
  return sortBy([...out.values()], (s) => [s.name]);
}

/** The service owning a logical path: the one with the longest directory prefix. */
export function serviceOf(services: readonly ServiceFact[], file: string): ServiceFact {
  let best: ServiceFact | undefined;
  for (const s of services) if (file.startsWith(s.dir) && (!best || s.dir.length > best.dir.length)) best = s;
  if (!best) throw new Error(`no service owns ${file}`);
  return best;
}
