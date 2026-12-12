import { MODULE_NAME, type DependencyType, type EdgeFact } from "../model.ts";

export interface ImportEdge {
  from: string;
  /** Project file, when the import targets one. */
  toFile?: string;
  /** External package, when the import targets one. */
  toPackage?: string;
  /** The specifier of an import that resolves to neither. */
  toUnresolved?: string;
  edge: EdgeFact;
}

const EXT_MODULE = /^ext:(.+)#<module>$/;
const UNRESOLVED = "unresolved:";

function fileOf(moduleId: string): string | undefined {
  const suffix = `#${MODULE_NAME}`;
  return moduleId.endsWith(suffix) && !moduleId.startsWith("ext:") && !moduleId.startsWith(UNRESOLVED) ? moduleId.slice(0, -suffix.length) : undefined;
}

/** Import edges whose importer is a project module, toward a project file, an external package or an unresolved specifier; other edge kinds are skipped. */
export function importEdges(edges: readonly EdgeFact[]): ImportEdge[] {
  const all = edges.filter((e) => e.kind === "imports");
  return all.flatMap((edge): ImportEdge[] => {
    const from = fileOf(edge.fromId);
    if (!from) return [];
    if (edge.toId.startsWith(UNRESOLVED)) return [{ from, toUnresolved: edge.toId.slice(UNRESOLVED.length), edge }];
    const toFile = fileOf(edge.toId);
    if (toFile) return [{ from, toFile, edge }];
    const pkg = EXT_MODULE.exec(edge.toId)?.[1];
    return pkg ? [{ from, toPackage: pkg, edge }] : [];
  });
}

/** What an import targets, for messages: the file, the package or the unresolved specifier. */
export function targetOf(e: ImportEdge): string {
  return e.toFile ?? e.toPackage ?? e.toUnresolved!;
}

export function dependencyTypesOf(e: ImportEdge): readonly DependencyType[] {
  return e.edge.dependencyTypes ?? [];
}

export function location(e: ImportEdge) {
  return { file: e.from, startLine: e.edge.provenance.startLine, endLine: e.edge.provenance.endLine };
}

export function importEvidence(e: ImportEdge) {
  return {
    from: e.from,
    to: targetOf(e),
    line: e.edge.provenance.startLine,
    specifier: e.edge.provenance.detail,
    dependencyTypes: dependencyTypesOf(e),
    provenance: { source: e.edge.provenance.source, confidence: e.edge.provenance.confidence },
  };
}
