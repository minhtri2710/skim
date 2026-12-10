import { findingId, type FindingFact, type Severity } from "../model.ts";

/** A scanner match before it becomes a finding. */
export interface ScanHit {
  ruleId: string;
  severity: Severity;
  file: string;
  line: number;
  /** Column (1-based) of the match; part of the finding id so two matches on one line stay distinct. */
  col: number;
  message: string;
  /** JSON evidence; must already be redacted. */
  evidence: Record<string, unknown>;
  confidence: number;
  detail?: string;
}

export function hitToFinding(h: ScanHit): FindingFact {
  const location = { file: h.file, startLine: h.line, endLine: h.line };
  return {
    id: findingId(h.ruleId, location, [`col:${h.col}`]),
    ruleId: h.ruleId,
    severity: h.severity,
    message: h.message,
    location,
    evidence: { ...h.evidence, provenance: { source: "scan", confidence: h.confidence, ...(h.detail ? { detail: h.detail } : {}) } },
  };
}

/** "AKIA...[20 chars]": the first 4 characters and the length, never more of the value. */
export function redact(value: string): string {
  return `${value.slice(0, 4)}...[${value.length} chars]`;
}

/** Shannon entropy in bits per character. */
export function entropy(s: string): number {
  const counts = new Map<string, number>();
  for (const c of s) counts.set(c, (counts.get(c) ?? 0) + 1);
  let h = 0;
  for (const n of counts.values()) {
    const p = n / s.length;
    h -= p * Math.log2(p);
  }
  return h;
}

export function basename(file: string): string {
  return file.slice(file.lastIndexOf("/") + 1);
}
