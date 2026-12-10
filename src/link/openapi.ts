import { isMap, isScalar, LineCounter, parseDocument } from "yaml";
import { sha256, type RouteFact } from "../model.ts";
import { basename } from "../scan/scan.ts";
import { normalizePath } from "./urls.ts";

const SPEC_FILE = /^(openapi|swagger)[\w.-]*\.(ya?ml|json)$/i;
const METHODS = new Set(["get", "put", "post", "delete", "options", "head", "patch", "trace"]);
/** Keys that document an operation without changing its contract. */
const PROSE = new Set(["description", "summary", "example", "examples", "externalDocs"]);

export function isApiSpec(file: string): boolean {
  return SPEC_FILE.test(basename(file));
}

type Json = null | boolean | number | string | Json[] | { [k: string]: Json };

/** JSON with sorted keys, prose dropped and local $refs inlined (a cycle keeps its $ref). */
function canonical(value: Json, root: Json, stack: readonly string[] = []): Json {
  if (Array.isArray(value)) return value.map((v) => canonical(v, root, stack));
  if (value === null || typeof value !== "object") return value;
  const ref = value.$ref;
  if (typeof ref === "string" && ref.startsWith("#/") && !stack.includes(ref)) {
    let at: Json = root;
    for (const part of ref.slice(2).split("/")) {
      const key = part.replace(/~1/g, "/").replace(/~0/g, "~");
      at = at !== null && typeof at === "object" && !Array.isArray(at) ? (at[key] ?? null) : null;
    }
    return canonical(at, root, [...stack, ref]);
  }
  const out: { [k: string]: Json } = {};
  for (const k of Object.keys(value).sort()) if (!PROSE.has(k)) out[k] = canonical(value[k]!, root, stack);
  return out;
}

/** Path prefix of the API: Swagger 2 basePath, or the path of the first OpenAPI 3 server URL. */
function basePath(doc: { [k: string]: Json }): string {
  if (typeof doc.basePath === "string") return doc.basePath;
  const servers = doc.servers;
  const url = Array.isArray(servers) && servers[0] !== null && typeof servers[0] === "object" && !Array.isArray(servers[0]) ? servers[0].url : undefined;
  if (typeof url !== "string") return "";
  return url.replace(/^[a-z][a-z0-9+.-]*:\/\/[^/]*/i, "");
}

/** Where a document comes from: the Backstage API entity it defines ("" for none) and the file line before its first line. */
interface SpecOrigin {
  api: string;
  lineOffset: number;
}

/**
 * Routes an OpenAPI 3 or Swagger 2 document declares, with provenance "declaration": method, normalized path
 * (with the base path), the deprecated flag and a hash of the operation's contract (parameters, request body
 * and responses with their schemas, prose excluded). Throws naming the file when it is not valid YAML/JSON.
 */
export function declaredRoutes(file: string, text: string, service: string, origin: SpecOrigin = { api: "", lineOffset: 0 }): RouteFact[] {
  const counter = new LineCounter();
  const doc = parseDocument(text, { lineCounter: counter });
  if (doc.errors.length > 0) throw new Error(`cannot parse ${file}: ${doc.errors[0]!.message}`);
  const js = doc.toJS({ maxAliasCount: 100 }) as Json;
  if (js === null || typeof js !== "object" || Array.isArray(js) || !(js.openapi || js.swagger)) return [];
  const paths = doc.get("paths", true);
  if (!isMap(paths)) return [];
  const prefix = basePath(js);
  const out: RouteFact[] = [];
  for (const pathPair of paths.items) {
    if (!isScalar(pathPair.key) || !isMap(pathPair.value)) continue;
    const raw = String(pathPair.key.value);
    const item = (js.paths as { [k: string]: { [k: string]: Json } })[raw]!;
    for (const opPair of pathPair.value.items) {
      if (!isScalar(opPair.key)) continue;
      const method = String(opPair.key.value).toLowerCase();
      if (!METHODS.has(method)) continue;
      const op = item[method] as { [k: string]: Json };
      const contract = { parameters: [...((item.parameters as Json[]) ?? []), ...((op.parameters as Json[]) ?? [])], requestBody: op.requestBody ?? null, responses: op.responses ?? null };
      const start = origin.lineOffset + counter.linePos(opPair.key.range![0]).line;
      const end = origin.lineOffset + counter.linePos(opPair.value && "range" in (opPair.value as object) ? (opPair.value as { range: [number, number, number] }).range[1] : opPair.key.range![1]).line;
      out.push({
        service,
        method: method.toUpperCase(),
        path: normalizePath(prefix + raw),
        handlerId: "",
        api: origin.api,
        deprecated: op.deprecated === true,
        schemaHash: sha256(JSON.stringify(canonical(contract as Json, js))),
        provenance: { source: "declaration", file, startLine: start, endLine: Math.max(start, end), confidence: 1, detail: `${method.toUpperCase()} ${prefix}${raw}` },
      });
    }
  }
  return out;
}
