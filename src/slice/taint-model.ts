import type { Language } from "../lang/registry.ts";
import type { Severity } from "../model.ts";

/** How tainted data reached a point: the source expression and the assignments it went through. */
interface Trace {
  source: { text: string; at: string };
  steps: string[];
}

/** Taint of a value: the rules whose sources reach it, each with the first trace found. */
export type Taint = Map<string, Trace>;

const MAX_STEPS = 8;

/** A called expression, normalized across languages. */
export interface CallInfo {
  /** Callee access chain, e.g. "pool.query" or "subprocess.run". */
  chain: string;
  /** Last name of the callee, e.g. "query". */
  member: string;
  /** Package of the callee: TS/JS from its declaration or import, other languages from the resolved call edge ("" for project code, "?" when unknown). */
  module: string;
}

/** Matches a callee (or, for sources, an access chain): pattern over the chain, and/or module and member regexes. */
interface Matcher {
  languages: ReadonlySet<Language> | null;
  pattern?: RegExp;
  module?: RegExp;
  member?: RegExp;
}

export interface SourceMatcher extends Matcher {
  rules: readonly string[];
}

export interface SanitizerMatcher extends Matcher {
  /** Rules whose taint the call removes. */
  rules: readonly string[];
}

export interface SinkMatcher extends Matcher {
  rule: string;
  /** Positional arguments that must not be tainted; null for every argument. */
  args: readonly number[] | null;
  /**
   * Process calls taking an argument vector from position from: an array or list argument, or (spread) the
   * arguments themselves. The call is injectable when the program is tainted, or the program is a shell run with
   * -c or /c and a later element is tainted. A command string at from (no known vector) is checked as a plain argument.
   */
  argv?: { from: number; spread: boolean };
  /** The call text must match (e.g. shell: true) or must not match (e.g. SafeLoader). */
  when?: RegExp;
  unless?: RegExp;
  /** A URL argument that starts with a fixed origin or a local path is safe (SSRF, open redirect). */
  fixedOriginSafe?: boolean;
  /** Non-call sinks (TS/JS): assignment to a property, or a JSX attribute. */
  property?: RegExp;
  jsxAttribute?: RegExp;
}

export interface TaintRuleInfo {
  id: string;
  severity: Severity;
  title: string;
  message?: string;
}

export interface CompiledTaint {
  rules: ReadonlyMap<string, TaintRuleInfo>;
  sources: readonly SourceMatcher[];
  sinks: readonly SinkMatcher[];
  sanitizers: readonly SanitizerMatcher[];
  /** Parameter annotations or decorators that make the parameter a source (NestJS @Body, Spring @RequestParam). */
  paramSources: readonly { languages: ReadonlySet<Language>; decorator: RegExp; rules: readonly string[] }[];
  /** Rules an allowlist guard (includes/has/test) cuts, and rules a prefix check (startsWith) cuts. */
  membershipGuard: readonly string[];
  prefixGuard: readonly string[];
}

/** One function on the way from the analyzed root to the sink; at is the call line, or the sink line for the last. */
export interface Frame {
  file: string;
  fnStart: number;
  at: number;
}

export interface TaintHit {
  rule: string;
  trace: Trace;
  sink: { text: string; file: string; startLine: number; endLine: number };
  frames: Frame[];
  /** type: the TypeScript compiler; scope: tree-sitter scopes, calls followed along scope or lsp edges. */
  provenance: { source: "type" | "scope"; confidence: number };
}

export function applies(m: Matcher, lang: Language): boolean {
  return m.languages === null || m.languages.has(lang);
}

export function matchesCall(m: Matcher, c: CallInfo): boolean {
  return (m.pattern === undefined || m.pattern.test(c.chain)) && (m.module === undefined || m.module.test(c.module)) && (m.member === undefined || m.member.test(c.member));
}

export function union(...ts: readonly (Taint | undefined)[]): Taint {
  const out: Taint = new Map();
  for (const t of ts) if (t) for (const [rule, trace] of t) if (!out.has(rule)) out.set(rule, trace);
  return out;
}

export function without(t: Taint, rules: readonly string[] | undefined): Taint {
  if (!rules || rules.length === 0 || t.size === 0) return t;
  const out: Taint = new Map(t);
  for (const r of rules) out.delete(r);
  return out;
}

/** The taint with one more step appended to each trace (bounded). */
export function through(t: Taint, step: string): Taint {
  const out: Taint = new Map();
  for (const [rule, trace] of t) out.set(rule, trace.steps.length >= MAX_STEPS ? trace : { source: trace.source, steps: [...trace.steps, step] });
  return out;
}

export function taintKey(t: Taint | undefined): string {
  return t ? [...t.entries()].map(([r, tr]) => `${r}@${tr.source.at}`).sort().join(",") : "-";
}

/** A URL or path argument whose text fixes the origin: "https://host/...", or a local "/path" (not "//host"). */
export const FIXED_ORIGIN = /^(https?:\/\/[^/\s"'`$]+\/|\/[^/\\])/;

export function flat(text: string, max = 120): string {
  const t = text.replace(/\s+/g, " ").trim();
  return t.length > max ? `${t.slice(0, max - 3)}...` : t;
}
