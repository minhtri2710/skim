import { MODULE_NAME, type EdgeFact } from "../model.ts";
import type { Store } from "../store/db.ts";

export interface ImportEdge {
  from: string;
  /** Project file, when the import targets one. */
  toFile?: string;
  /** External package, when the import targets one. */
  toPackage?: string;
  edge: EdgeFact;
}

const EXT_MODULE = /^ext:(.+)#<module>$/;

export function fileOf(moduleId: string): string | undefined {
  const suffix = `#${MODULE_NAME}`;
  return moduleId.endsWith(suffix) && !moduleId.startsWith("ext:") ? moduleId.slice(0, -suffix.length) : undefined;
}

/** Import edges whose importer is a project module, toward a project file or an external package. */
export function importEdges(store: Store): ImportEdge[] {
  return store.listEdges("imports").flatMap((edge): ImportEdge[] => {
    const from = fileOf(edge.fromId);
    if (!from) return [];
    const toFile = fileOf(edge.toId);
    if (toFile) return [{ from, toFile, edge }];
    const pkg = EXT_MODULE.exec(edge.toId)?.[1];
    return pkg ? [{ from, toPackage: pkg, edge }] : [];
  });
}

export function location(e: ImportEdge) {
  return { file: e.from, startLine: e.edge.provenance.startLine, endLine: e.edge.provenance.endLine };
}

export function importEvidence(e: ImportEdge) {
  return {
    from: e.from,
    to: e.toFile ?? e.toPackage,
    line: e.edge.provenance.startLine,
    specifier: e.edge.provenance.detail,
    provenance: { source: e.edge.provenance.source, confidence: e.edge.provenance.confidence },
  };
}

