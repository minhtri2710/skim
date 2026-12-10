import type { Language } from "./lang/registry.ts";

/**
 * ast: TS syntax; type: TS compiler resolution; syntax: tree-sitter facts of other languages, resolved by name;
 * declaration: OpenAPI and config declarations; scan: secret, IaC and audit scanners; rule, decision, git.
 */
export type ProvenanceSource = "ast" | "type" | "syntax" | "declaration" | "scan" | "rule" | "decision" | "git";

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

export type SymbolKind =
  | "module"
  | "function"
  | "method"
  | "class"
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
}

/**
 * "overrides": a method to the base-class or interface member it implements; call dispatch follows these edges in reverse.
 * "references": a function value used without calling it (e.g. a handler passed to a router).
 * "reads": a symbol reads a module-level variable; it carries data dependence, not control flow.
 */
export type EdgeKind = "imports" | "calls" | "instantiates" | "references" | "reads" | "overrides" | "handles-route" | "consumes-queue";

export interface EdgeFact {
  fromId: string;
  /** A project symbol id, or "ext:<package>#<name>". Not a foreign key. */
  toId: string;
  kind: EdgeKind;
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

export interface Location {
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
