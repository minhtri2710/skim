import { posix } from "node:path";
import { readFileSync } from "node:fs";
import { isMap, isScalar, LineCounter, parseAllDocuments, Scalar, type Document } from "yaml";
import type { ComponentFact, Provenance } from "../model.ts";
import { basename } from "../scan/scan.ts";
import type { Workspace } from "../workspace/workspace.ts";

const CATALOG_FILE = /^catalog-info\.ya?ml$/;
/** Backstage placeholders that read a file next to the catalog file. */
const FILE_SUBSTITUTIONS = ["$text", "$yaml", "$json"];

function isCatalogFile(file: string): boolean {
  return CATALOG_FILE.test(basename(file));
}

/** A Component entity and the logical directory of its catalog file ("" or "<dir>/"). */
export interface CatalogComponent extends ComponentFact {
  name: string;
  dir: string;
}

/** An OpenAPI document: its logical file, its text and the file line before the text's first line. */
interface ApiDefinition {
  file: string;
  text: string;
  lineOffset: number;
}

interface CatalogApi {
  name: string;
  owner: string;
  type: string;
  /** Null when the entity has no usable definition (a caveat says why). */
  definition: ApiDefinition | null;
  provenance: Provenance;
}

export interface Catalog {
  /** In file order, then document order. */
  components: CatalogComponent[];
  /** By entity name. */
  apis: Map<string, CatalogApi>;
  /** Caveats: files that do not parse, entities without a name, definitions that cannot be read. */
  warnings: string[];
}

type Json = null | boolean | number | string | Json[] | { [k: string]: Json };

const str = (v: Json | undefined): string => (typeof v === "string" ? v : "");
const obj = (v: Json | undefined): { [k: string]: Json } => (v !== null && typeof v === "object" && !Array.isArray(v) ? v : {});

/** "api:default/payments" and "payments" name the same entity: the kind and the default namespace are dropped. */
function entityName(ref: string): string {
  const noKind = ref.replace(/^[A-Za-z]+:/, "");
  return noKind.startsWith("default/") ? noKind.slice("default/".length) : noKind;
}

function names(v: Json | undefined): string[] {
  return Array.isArray(v) ? [...new Set(v.filter((x): x is string => typeof x === "string").map(entityName))].sort() : [];
}

/** The definition of an API entity: inline text (line-mapped for block scalars) or a substituted local file. */
function definitionOf(doc: Document, file: string, counter: LineCounter, present: ReadonlySet<string>, ws: Workspace, warn: (m: string) => void, name: string): ApiDefinition | null {
  const node = doc.getIn(["spec", "definition"], true);
  if (node === undefined || node === null) return null;
  if (isScalar(node) && typeof node.value === "string") {
    const at = counter.linePos(node.range![0]).line;
    const block = node.type === Scalar.BLOCK_LITERAL || node.type === Scalar.BLOCK_FOLDED;
    return { file, text: node.value, lineOffset: block ? at : at - 1 };
  }
  if (isMap(node)) {
    const def = obj(node.toJSON() as Json);
    const key = FILE_SUBSTITUTIONS.find((k) => typeof def[k] === "string");
    if (key !== undefined) {
      const ref = def[key] as string;
      if (/^[a-z][a-z0-9+.-]*:/i.test(ref)) {
        warn(`catalog: ${file}: API ${name} definition ${key} ${ref} is not a local file; skim does not fetch it`);
        return null;
      }
      const target = posix.normalize(posix.join(posix.dirname(file), ref));
      if (!present.has(target)) {
        warn(`catalog: ${file}: API ${name} definition ${key} ${ref} names no indexed file (${target})`);
        return null;
      }
      return { file: target, text: readFileSync(ws.absPath(target), "utf8"), lineOffset: 0 };
    }
  }
  warn(`catalog: ${file}: API ${name} definition is neither text nor a $text/$yaml/$json file reference`);
  return null;
}

/**
 * Backstage entities of the workspace's catalog-info.yaml files (every YAML document of each): Component and
 * API entities with provenance "declaration"; other kinds are ignored. A file that does not parse, or an entity
 * without metadata.name, is a caveat and contributes nothing.
 */
export function readCatalog(ws: Workspace, files: readonly string[]): Catalog {
  const present = new Set(files);
  const out: Catalog = { components: [], apis: new Map(), warnings: [] };
  const warn = (m: string) => out.warnings.push(m);
  for (const file of files.filter(isCatalogFile)) {
    const counter = new LineCounter();
    const docs = parseAllDocuments(readFileSync(ws.absPath(file), "utf8"), { lineCounter: counter });
    const broken = Array.isArray(docs) ? docs.find((d) => d.errors.length > 0) : undefined;
    if (broken) {
      warn(`catalog: cannot parse ${file}: ${broken.errors[0]!.message.split("\n")[0]}`);
      continue;
    }
    for (const doc of docs) {
      const entity = obj(doc.toJS({ maxAliasCount: 100 }) as Json);
      const kind = str(entity.kind);
      if (kind !== "Component" && kind !== "API") continue;
      const startLine = counter.linePos(doc.range[0]).line;
      const endLine = Math.max(startLine, counter.linePos(Math.max(doc.range[0], doc.range[1] - 1)).line);
      const metadata = obj(entity.metadata);
      const spec = obj(entity.spec);
      const rawName = str(metadata.name);
      if (rawName === "") {
        warn(`catalog: ${file}:${startLine}: ${kind} entity without metadata.name skipped`);
        continue;
      }
      const ns = str(metadata.namespace);
      const name = ns === "" || ns === "default" ? rawName : `${ns}/${rawName}`;
      const provenance: Provenance = { source: "declaration", file, startLine, endLine, confidence: 1, detail: `${kind} ${name}` };
      if (kind === "Component") {
        const slash = file.lastIndexOf("/");
        out.components.push({
          name,
          dir: file.slice(0, slash + 1),
          owner: str(spec.owner),
          system: str(spec.system),
          lifecycle: str(spec.lifecycle),
          providesApis: names(spec.providesApis),
          consumesApis: names(spec.consumesApis),
          provenance,
        });
      } else if (out.apis.has(name)) {
        warn(`catalog: ${file}:${startLine}: API ${name} is declared again (first at ${out.apis.get(name)!.provenance.file}:${out.apis.get(name)!.provenance.startLine}); skipped`);
      } else {
        out.apis.set(name, { name, owner: str(spec.owner), type: str(spec.type), definition: definitionOf(doc, file, counter, present, ws, warn, name), provenance });
      }
    }
  }
  return out;
}
