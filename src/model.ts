import type { Language } from "./lang/registry.ts";

/**
 * ast: TS syntax; type: TS compiler resolution; syntax: tree-sitter facts of other languages (symbols, imports,
 * catalog matches by import); scope: tree-sitter call edges and effects resolved through lexical scopes and
 * declared or inferred types; lsp: call edges a local language server reported (opt-in); declaration: OpenAPI
 * and config declarations (OpenAPI documents, Backstage catalog entities); scan: secret, IaC and audit scanners; rule, decision, git.
 */
export type ProvenanceSource = "ast" | "type" | "syntax" | "scope" | "lsp" | "declaration" | "scan" | "rule" | "decision" | "git";

export interface Provenance {
  source: ProvenanceSource;
  file: string;
  startLine: number;
  endLine: number;
  /** 0..1 */
  confidence: number;
  detail: string;
}

/** 1-based lines and columns. */
export interface Range {
  startLine: number;
  startCol: number;
  endLine: number;
  endCol: number;
}

export interface ProjectFact {
  /** "" for the implicit single project. */
  name: string;
  /** Configured path, relative to the workspace root. */
  path: string;
}

export interface FileFact {
  /** Logical path: join(project name, project-relative path). */
  path: string;
  project: string;
  language: Language;
  contentHash: string;
  merkleHash: string;
}

/** A module is represented as the symbol "<relpath>#<module>" of kind "module". */
export const MODULE_NAME = "<module>";

/** interface, type and enum: TS declarations; field: a class property (TS, Java), a Go struct field or a TS enum member. */
export type SymbolKind =
  | "module"
  | "function"
  | "method"
  | "class"
  | "interface"
  | "type"
  | "enum"
  | "field"
  | "variable"
  | "arrow"
  | "route-handler"
  | "consumer";

export interface SymbolFact {
  /** "<relpath>#<qualifiedName>" */
  id: string;
  kind: SymbolKind;
  name: string;
  file: string;
  range: Range;
  exported: boolean;
  signature: string;
  /** sha256 of the symbol's own tokens (comments and whitespace excluded, nested symbols replaced by placeholders). */
  bodyHash: string;
  /** Names of its decorators, annotations or attributes as written without "@" ("Get", "router.get"), in source order. */
  decorators: string[];
}

/**
 * "overrides": a method to the base-class or interface member it implements; call dispatch follows these edges in reverse.
 * "references": a function value used without calling it (e.g. a handler passed to a router).
 * "reads": a symbol reads a module-level variable; it carries data dependence, not control flow.
 * "calls-route": an outbound HTTP call to a route key "route:<service> <METHOD> <path>" (see routeKey).
 * "publishes-to": a queue publish to a consumer of the same topic. Both link services, are rebuilt on every
 * index, and stay out of the call graph: slices and rules do not cross a network hop.
 */
export type EdgeKind =
  | "imports"
  | "calls"
  | "instantiates"
  | "references"
  | "reads"
  | "overrides"
  | "handles-route"
  | "consumes-queue"
  | "calls-route"
  | "publishes-to";

/**
 * A deployable unit: a workspace project, or a directory inside one with its own package.json, go.mod,
 * pyproject.toml or a Backstage Component entity in catalog-info.yaml (whose metadata.name then names it).
 */
export interface ServiceFact {
  name: string;
  /** Logical directory prefix of its files: "" or "<dir>/". */
  dir: string;
  /** Logical path of the manifest, "" when the project has none. */
  manifest: string;
  /** The Backstage Component entity describing it, or null. */
  component: ComponentFact | null;
}

/** A Backstage Component entity (catalog-info.yaml); provenance "declaration" at the entity's document. */
export interface ComponentFact {
  /** spec.owner as written ("group:payments-team"), "" when absent; likewise system and lifecycle. */
  owner: string;
  system: string;
  lifecycle: string;
  /** API entity names (kind and the default namespace stripped), sorted. */
  providesApis: string[];
  consumesApis: string[];
  provenance: Provenance;
}

/**
 * An HTTP route a service serves: from a route registration in code (handlerId set) or from an OpenAPI/Swagger
 * document (provenance "declaration", handlerId ""), found by file name or as the definition of a Backstage API entity.
 */
export interface RouteFact {
  service: string;
  method: string;
  /** Normalized template: "/payments/{}/refund". */
  path: string;
  handlerId: string;
  /** Name of the Backstage API entity whose definition declares it, "" otherwise. */
  api: string;
  deprecated: boolean;
  /** sha256 of the declared contract (parameters, request body, responses); "" for code routes. */
  schemaHash: string;
  provenance: Provenance;
}

export function routeKey(r: Pick<RouteFact, "service" | "method" | "path">): string {
  return `route:${r.service} ${r.method} ${r.path}`;
}

/**
 * How an import edge depends on its target, in dependency-cruiser's vocabulary: local (a project file), npm,
 * npm-dev, npm-optional, npm-peer, npm-bundled (the package.json fields declaring the package), npm-no-pkg (a package
 * the nearest package.json does not declare), npm-unknown (a package with no package.json above the importer), core
 * (node:, bun: and Node builtins), aliased (a project file reached through a bare specifier: tsconfig paths or a
 * #subpath import), type-only (erased at compile time), dynamic-import (import()), exotic-require (loaded through a
 * configured exoticRequireStrings function), unknown (unresolved, or an external module of a language skim cannot
 * classify).
 */
export const DEPENDENCY_TYPES = [
  "local",
  "npm",
  "npm-dev",
  "npm-optional",
  "npm-peer",
  "npm-bundled",
  "npm-no-pkg",
  "npm-unknown",
  "core",
  "aliased",
  "type-only",
  "dynamic-import",
  "exotic-require",
  "unknown",
] as const;
export type DependencyType = (typeof DEPENDENCY_TYPES)[number];

export interface EdgeFact {
  fromId: string;
  /** A project symbol id, or "ext:<package>#<name>". Not a foreign key. */
  toId: string;
  kind: EdgeKind;
  /** Imports edges only: their dependency types, in DEPENDENCY_TYPES order. */
  dependencyTypes?: DependencyType[];
  provenance: Provenance;
}

export const REF_KINDS = ["call", "read", "write", "type", "import"] as const;
/** Provenance detail of a read of a class or enum by a computed member name (this[key], getattr(self, name), Object.values(E)): any member may be used. */
export const DYNAMIC_MEMBER_ACCESS = "dynamic member access";
/** How a reference uses its target: called, read, assigned, named as a type, or named in an import or export clause. */
export type RefKind = (typeof REF_KINDS)[number];

/** One occurrence of a project symbol's name in code; provenance.file is the file the occurrence is in. */
export interface RefFact {
  /** The innermost symbol containing the occurrence (the module for top-level code). */
  fromId: string;
  /** A project symbol id. */
  toId: string;
  kind: RefKind;
  /** The name's exact range in provenance.file. */
  range: Range;
  provenance: Provenance;
}

export const EFFECT_KINDS = ["http-out", "db-read", "db-write", "queue-publish", "queue-consume", "fs-write", "fs-read", "process"] as const;
export type EffectKind = (typeof EFFECT_KINDS)[number];

export interface EffectFact {
  symbolId: string;
  kind: EffectKind;
  target: string;
  operation: string;
  /** True when the operation is safe to repeat (upsert, ON CONFLICT, INSERT IGNORE, reads). */
  idempotent: boolean;
  callSite: Range;
  provenance: Provenance;
}

export const ENTRY_POINT_KINDS = ["http", "webhook", "queue", "cron", "cli"] as const;
export type EntryPointKind = (typeof ENTRY_POINT_KINDS)[number];

export interface EntryPointFact {
  symbolId: string;
  kind: EntryPointKind;
  retryable: boolean;
  /** Trigger description, e.g. "POST /webhooks/stripe" or a queue topic. */
  detail: string;
  provenance: Provenance;
}

export type Severity = "error" | "warning" | "note";

interface Location {
  file: string;
  startLine: number;
  endLine: number;
}

export interface FindingFact {
  /** sha256(ruleId + primary location + evidence symbol ids) */
  id: string;
  ruleId: string;
  severity: Severity;
  message: string;
  location: Location;
  /** JSON-serializable evidence slice. */
  evidence: unknown;
}

export type VerdictValue = "confirmed" | "rejected" | "uncertain";

export interface VerdictFact {
  findingId: string;
  inputHash: string;
  model: string;
  verdict: VerdictValue;
  /** P(real) from the decision model, 0..1. */
  probability: number;
}

export function symbolId(file: string, qualifiedName: string): string {
  return `${file}#${qualifiedName}`;
}

export function moduleId(file: string): string {
  return symbolId(file, MODULE_NAME);
}

export function sha256(text: string): string {
  return new Bun.CryptoHasher("sha256").update(text).digest("hex");
}

export function findingId(ruleId: string, location: Location, evidenceSymbolIds: readonly string[]): string {
  const ids = [...new Set(evidenceSymbolIds)].sort();
  return sha256(JSON.stringify([ruleId, location.file, location.startLine, location.endLine, ids]));
}
