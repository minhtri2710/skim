import type { ServiceFact } from "../model.ts";
import { sortBy } from "../sort.ts";
import type { Workspace } from "../workspace/workspace.ts";
import type { CatalogComponent } from "./catalog.ts";

/** Files that make their directory a service of its own inside a project. */
const SERVICE_MANIFESTS = ["package.json", "go.mod", "pyproject.toml"];

const ROOT_SERVICE = "(root)";

/**
 * Services of a workspace: each project, plus each directory inside one holding a package.json, go.mod,
 * pyproject.toml or a catalog-info.yaml with a Component entity. A service is named by its Component's
 * metadata.name, else by its project or logical directory; a Component name another service already has is a
 * warning and keeps the directory name. A directory with several Components takes the first.
 */
export function discoverServices(ws: Workspace, files: readonly string[], components: readonly CatalogComponent[], warn: (m: string) => void): ServiceFact[] {
  const present = new Set(files);
  const out = new Map<string, ServiceFact>();
  for (const p of ws.projects) {
    const manifest = SERVICE_MANIFESTS.map((m) => p.prefix + m).find((m) => present.has(m)) ?? "";
    out.set(p.prefix, { name: p.name === "" ? ROOT_SERVICE : p.name, dir: p.prefix, manifest, component: null });
  }
  for (const f of files) {
    const slash = f.lastIndexOf("/");
    if (slash < 0 || !SERVICE_MANIFESTS.includes(f.slice(slash + 1))) continue;
    const dir = f.slice(0, slash + 1);
    if (out.has(dir)) continue;
    out.set(dir, { name: dir.slice(0, -1), dir, manifest: f, component: null });
  }
  for (const c of components) {
    const existing = out.get(c.dir);
    if (existing?.component) {
      warn(`catalog: ${c.provenance.file}:${c.provenance.startLine}: Component ${c.name} skipped; ${existing.component.provenance.file}:${existing.component.provenance.startLine} already describes this directory`);
      continue;
    }
    const { name, dir: _dir, ...component } = c;
    out.set(c.dir, { name: existing?.name ?? c.dir.slice(0, -1), dir: c.dir, manifest: existing?.manifest ?? "", component });
  }
  // Component names replace directory names in directory order; a name already in use keeps the directory name
  for (const c of components) {
    const s = out.get(c.dir)!;
    if (s.component?.provenance !== c.provenance || s.name === c.name) continue;
    if ([...out.values()].some((o) => o.name === c.name)) {
      warn(`catalog: ${c.provenance.file}:${c.provenance.startLine}: Component name ${c.name} is already a service name; the service keeps the name ${s.name}`);
    } else {
      out.set(c.dir, { ...s, name: c.name });
    }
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
