import type { Node } from "@vscode/tree-sitter-wasm";
import ts from "typescript";
import { compileCatalog } from "../lang/catalog.ts";
import { isSyntaxLanguage, isTypeScriptFamily, type Language, type SyntaxLanguage } from "../lang/registry.ts";
import { SyntaxProject } from "../lang/syntax.ts";
import { GRAMMAR_VERSION, loadGrammars, type Grammars } from "../lang/treesitter.ts";
import { findingId, type FindingFact } from "../model.ts";
import { redact } from "../scan/scan.ts";
import type { SourceView } from "../slice/source.ts";
import type { Store } from "../store/db.ts";
import { discoverFiles, type Workspace } from "../workspace/workspace.ts";
import { whereRegex, type PatternFormula, type PatternRule, type RulesConfig } from "./config.ts";
import { BUILTIN_PATTERNS } from "./pattern-pack.ts";
import { CheckCache, type PhaseFindings } from "./cache.ts";

/**
 * Structural pattern rules (semgrep/ast-grep style). A pattern is a snippet in the rule's language with
 * metavariables: $X binds one node, $$$X a sequence of sibling nodes, $_ and $$$ match without binding; inside a
 * string literal ("$X", `$$$`, f"$$$") a metavariable matches any literal of the same kind and prefix. Snippets and
 * target files are parsed by the same parser (TS compiler for TS/JS, tree-sitter otherwise) into one node shape, without
 * comments and separator tokens. A pattern node matches a node of the same kind whose children match in order; a
 * child field the pattern leaves out (type annotations, modifiers, decorators, defaults, type arguments) matches
 * anything. A repeated metavariable must bind equal code (whitespace aside).
 */

/** A parsed node in a parser-neutral shape. */
interface GNode {
  kind: string;
  /** Field of the parent the node fills: tree-sitter field name or TS property name. */
  field: string | null;
  /** False for anonymous tokens: punctuation, operators, keywords. */
  named: boolean;
  leaf: boolean;
  start: number;
  end: number;
  line: number;
  col: number;
  endLine: number;
  kids: GNode[];
  parent: GNode | null;
  lit: Lit | null;
  src: string;
  ts: ts.Node | null;
}

/** A string literal: family groups the node kinds one literal metavariable matches; prefix is f, r, b, ... */
interface Lit {
  family: string;
  prefix: string;
  content: string | null;
}

interface Tree {
  root: GNode;
  /** Every node in pre-order. */
  nodes: GNode[];
}

const text = (n: GNode): string => n.src.slice(n.start, n.end);
const collapse = (s: string): string => s.replace(/\s+/g, " ").trim();
const cut = (s: string, max: number): string => (s.length > max ? `${s.slice(0, max - 3)}...` : s);

// --- TypeScript compiler trees ----------------------------------------------------------------------------------

const K = ts.SyntaxKind;
const TS_DROP = new Set<ts.SyntaxKind>([
  K.CommaToken,
  K.SemicolonToken,
  K.OpenParenToken,
  K.CloseParenToken,
  K.OpenBraceToken,
  K.CloseBraceToken,
  K.OpenBracketToken,
  K.CloseBracketToken,
  K.ColonToken,
  K.DotToken,
  K.EndOfFileToken,
]);
/** Node properties that are not syntax children. */
const TS_NOT_FIELDS = new Set(["parent", "original", "symbol", "localSymbol", "locals", "nextContainer", "flowNode", "endFlowNode", "returnFlowNode", "emitNode", "jsDoc", "jsDocCache", "_children"]);
const TS_LIT: Partial<Record<ts.SyntaxKind, string>> = {
  [K.StringLiteral]: "ts-string",
  [K.NoSubstitutionTemplateLiteral]: "ts-template",
  [K.TemplateExpression]: "ts-template",
};
const LIT_KINDS: Record<string, string[]> = {
  "ts-string": [String(K.StringLiteral)],
  "ts-template": [String(K.NoSubstitutionTemplateLiteral), String(K.TemplateExpression)],
};

/** Property name of each syntax child of a TS node (SyntaxList children map to their NodeArray property). */
function tsFields(n: ts.Node): (kid: ts.Node) => string | null {
  const nodes = new Map<ts.Node, string>();
  const arrays: { pos: number; end: number; key: string }[] = [];
  for (const [key, value] of Object.entries(n)) {
    if (TS_NOT_FIELDS.has(key) || value === null || typeof value !== "object") continue;
    if (Array.isArray(value)) {
      const arr = value as unknown as ts.NodeArray<ts.Node>;
      if (typeof arr.pos === "number") arrays.push({ pos: arr.pos, end: arr.end, key });
    } else if (typeof (value as ts.Node).kind === "number") nodes.set(value as ts.Node, key);
  }
  return (kid) => nodes.get(kid) ?? (kid.kind === K.SyntaxList ? (arrays.find((a) => a.pos === kid.pos && a.end === kid.end)?.key ?? null) : null);
}

function fromTs(sf: ts.SourceFile): Tree {
  const nodes: GNode[] = [];
  const build = (n: ts.Node, field: string | null, parent: GNode | null): GNode => {
    const start = n.kind === K.SourceFile ? 0 : n.getStart(sf);
    const from = sf.getLineAndCharacterOfPosition(start);
    const kids = n.getChildren(sf);
    const lit = TS_LIT[n.kind];
    const g: GNode = {
      kind: String(n.kind),
      field,
      named: !((n.kind >= K.FirstPunctuation && n.kind <= K.LastPunctuation) || (n.kind >= K.FirstKeyword && n.kind <= K.LastKeyword)),
      leaf: kids.length === 0,
      start,
      end: n.end,
      line: from.line + 1,
      col: from.character + 1,
      endLine: sf.getLineAndCharacterOfPosition(n.end).line + 1,
      kids: [],
      parent,
      lit: lit ? { family: lit, prefix: "", content: ts.isStringLiteral(n) || ts.isNoSubstitutionTemplateLiteral(n) ? n.text : null } : null,
      src: sf.text,
      ts: n,
    };
    nodes.push(g);
    const fieldOf = tsFields(n);
    for (const k of kids) {
      if (TS_DROP.has(k.kind) || (k.kind >= K.FirstJSDocNode && k.kind <= K.LastJSDocNode)) continue;
      g.kids.push(build(k, fieldOf(k), g));
    }
    return g;
  };
  return { root: build(sf, null, null), nodes };
}

// --- tree-sitter trees ------------------------------------------------------------------------------------------

const SYNTAX_DROP = new Set([",", ";", "(", ")", "{", "}", "[", "]", ":", "."]);
const STRING_TYPES = new Set(["string", "string_literal", "interpreted_string_literal", "raw_string_literal", "template_string", "encapsed_string", "line_string_literal", "multi_line_string_literal"]);
const QUOTES = /^('''|"""|'|"|`)|('''|"""|'|"|`)$/g;

/**
 * Dart has no call or member-access node: a.b(c) parses as the run "a, selector .b, selector (c)" inside the
 * enclosing node. Each selector is folded with the code before it into a "selector_expression", so a.b(c) is one
 * node that a metavariable can bind and a pattern can match at, the same shape in patterns and targets.
 */
function foldSelectors(kids: GNode[], parent: GNode): GNode[] {
  const out: GNode[] = [];
  for (const k of kids) {
    const prev = out[out.length - 1];
    if (k.kind !== "selector" || !prev?.named) {
      out.push(k);
      continue;
    }
    const s: GNode = { ...prev, kind: "selector_expression", leaf: false, end: k.end, endLine: k.endLine, kids: [prev, k], parent, lit: null };
    // the fold takes the field of the run's first node; inside it neither part has one, as in a pattern
    prev.parent = s;
    prev.field = null;
    k.parent = s;
    k.field = null;
    out[out.length - 1] = s;
  }
  return out;
}

function fromSyntax(root: Node, src: string, lang: SyntaxLanguage): Tree {
  const build = (n: Node, field: string | null, parent: GNode | null): GNode => {
    let lit: Lit | null = null;
    if (STRING_TYPES.has(n.type)) {
      const prefix = /^[A-Za-z]*/.exec(n.text)![0];
      lit = { family: n.type, prefix: prefix.toLowerCase(), content: n.text.slice(prefix.length).replace(QUOTES, "") };
    }
    const g: GNode = {
      kind: n.type,
      field,
      named: n.isNamed,
      leaf: n.childCount === 0,
      start: n.startIndex,
      end: n.endIndex,
      line: n.startPosition.row + 1,
      col: n.startPosition.column + 1,
      endLine: n.endPosition.row + 1,
      kids: [],
      parent,
      lit,
      src,
      ts: null,
    };
    for (let i = 0; i < n.childCount; i++) {
      const c = n.child(i);
      if (!c || /comment/.test(c.type) || (!c.isNamed && (SYNTAX_DROP.has(c.type) || c.text.trim() === ""))) continue;
      g.kids.push(build(c, n.fieldNameForChild(i), g));
    }
    if (lang === "dart") g.kids = foldSelectors(g.kids, g);
    return g;
  };
  const top = build(root, null, null);
  const nodes: GNode[] = [];
  const walk = (n: GNode): void => {
    nodes.push(n);
    for (const k of n.kids) walk(k);
  };
  walk(top);
  return { root: top, nodes };
}

function parseSyntax(grammars: Grammars, lang: SyntaxLanguage, src: string): { tree: Tree; error: boolean } {
  const t = grammars.parse(lang, src);
  try {
    return { tree: fromSyntax(t.rootNode, src, lang), error: t.rootNode.hasError };
  } finally {
    t.delete();
  }
}

// --- patterns ---------------------------------------------------------------------------------------------------

const MV = /^__mv(s?)_([A-Z0-9_]*)$/;

interface Pat {
  node: GNode;
  mv: { name: string; seq: boolean } | null;
  lit: { name: string; family: string; prefix: string } | null;
  kids: Pat[];
  /** Fields and kinds of the children, for the children a target may have beyond the pattern. */
  fields: Set<string>;
  kinds: Set<string>;
}

function toPat(n: GNode): Pat {
  const m = MV.exec(collapse(text(n)).replace(/;$/, ""));
  const lm = n.lit?.content != null ? MV.exec(n.lit.content.trim()) : null;
  const kids = m || lm ? [] : n.kids.map(toPat);
  return {
    node: n,
    mv: m ? { name: m[2]!, seq: m[1] === "s" } : null,
    lit: lm && n.lit ? { name: lm[2]!, family: n.lit.family, prefix: n.lit.prefix } : null,
    kids,
    fields: new Set(n.kids.map((k) => k.field).filter((f): f is string => f !== null)),
    kinds: new Set(n.kids.map((k) => k.kind)),
  };
}

/** Pattern text with metavariables as identifiers every parser accepts. */
function substitute(snippet: string): string {
  return snippet.replace(/\$\$\$([A-Z_][A-Z0-9_]*)?/g, (_, n: string | undefined) => `__mvs_${n ?? ""}`).replace(/\$([A-Z_][A-Z0-9_]*)/g, "__mv_$1");
}

/** Code around a snippet so that it parses as an expression, statement or declaration of the language. */
const WRAPPERS: Partial<Record<Language, [string, string][]>> = {
  typescript: [["", ""], ["(", ")"], ["class _P {\n", "\n}"]],
  javascript: [["", ""], ["(", ")"], ["class _P {\n", "\n}"]],
  go: [["package _p\nfunc _() {\n", "\n}"], ["package _p\n", ""], ["package _p\nvar _ = ", ""]],
  java: [["", ""], ["", ";"], ["class _P {\n", "\n}"], ["class _P { void _m() {\n", "\n} }"]],
  kotlin: [["", ""], ["class _P {\n", "\n}"], ["fun _f() {\n", "\n}"]],
  swift: [["", ""], ["class _P {\n", "\n}"], ["func _f() {\n", "\n}"]],
  scala: [["", ""], ["object _P {\n  def _m = {\n", "\n  }\n}"], ["object _P {\n", "\n}"]],
  dart: [["", ""], ["void _f() {\n", "\n}"], ["void _f() {\n", ";\n}"], ["class _P {\n", "\n}"]],
  elixir: [["", ""], ["defmodule P_ do\n", "\nend"]],
  lua: [["", ""], ["local _ = ", ""], ["function _f()\n", "\nend"]],
};

function compileSnippet(snippet: string, lang: Language, grammars: Grammars, where: string): Pat {
  const body = substitute(snippet).trim();
  for (const [before, after] of WRAPPERS[lang] ?? [["", ""]]) {
    const src = before + body + after;
    let tree: Tree;
    if (isTypeScriptFamily(lang)) {
      const sf = ts.createSourceFile("pattern.ts", src, ts.ScriptTarget.Latest, false, ts.ScriptKind.TS);
      if ((sf as unknown as { parseDiagnostics: unknown[] }).parseDiagnostics.length > 0) continue;
      tree = fromTs(sf);
    } else if (isSyntaxLanguage(lang)) {
      const parsed = parseSyntax(grammars, lang, src);
      if (parsed.error) continue;
      tree = parsed.tree;
    } else break;
    const start = before.length;
    const ends = new Set([start + body.length, start + body.replace(/;$/, "").length]);
    let best: { node: GNode; depth: number } | null = null;
    for (const n of tree.nodes) {
      // the root spans any snippet a wrapper leaves bare; it is never the snippet's own node
      if (n.parent === null || n.start !== start || !ends.has(n.end)) continue;
      let depth = 0;
      for (let p: GNode | null = n.parent; p; p = p.parent) depth++;
      if (!best || depth > best.depth) best = { node: n, depth };
    }
    if (best) return toPat(best.node);
  }
  throw new Error(`${where}: ${JSON.stringify(snippet)} does not parse as one ${lang} expression, statement or declaration`);
}

type Formula = { k: "pat"; pat: Pat } | { k: "any"; of: Formula[] } | { k: "all"; pos: Formula[]; neg: Formula[] };

function compileFormula(f: PatternFormula, lang: Language, grammars: Grammars, where: string): Formula {
  if (typeof f === "string") return { k: "pat", pat: compileSnippet(f, lang, grammars, where) };
  if ("any" in f) return { k: "any", of: f.any.map((x) => compileFormula(x, lang, grammars, where)) };
  const pos: Formula[] = [];
  const neg: Formula[] = [];
  for (const x of f.all) {
    if (typeof x === "object" && "not" in x) neg.push(compileFormula(x.not, lang, grammars, where));
    else pos.push(compileFormula(x, lang, grammars, where));
  }
  if (pos.length === 0) throw new Error(`${where}: all needs at least one positive pattern`);
  return { k: "all", pos, neg };
}

/** Node kinds a formula can match at; null when any kind can (a bare metavariable). */
function rootKinds(f: Formula): Set<string> | null {
  if (f.k === "pat") {
    if (f.pat.mv) return null;
    if (f.pat.lit) return new Set(LIT_KINDS[f.pat.lit.family] ?? [f.pat.lit.family]);
    return new Set([f.pat.node.kind]);
  }
  if (f.k === "all") return rootKinds(f.pos[0]!);
  const out = new Set<string>();
  for (const x of f.of) {
    const ks = rootKinds(x);
    if (ks === null) return null;
    for (const k of ks) out.add(k);
  }
  return out;
}

function formulaNames(f: PatternFormula, out: Set<string>): void {
  if (typeof f === "string") {
    for (const m of f.matchAll(/\$(?:\$\$)?([A-Z_][A-Z0-9_]*)/g)) out.add(m[1]!);
  } else if ("any" in f) for (const x of f.any) formulaNames(x, out);
  else for (const x of f.all) formulaNames(typeof x === "object" && "not" in x ? x.not : x, out);
}

// --- required words --------------------------------------------------------------------------------------------

/**
 * Words a file must contain for a formula to match in it: a pattern's leaves match target leaves of equal text, and
 * a target leaf's text is a slice of the file, so every identifier-shaped leaf of a pattern (not a metavariable) occurs
 * in any file it matches. true: no word is required.
 */
export type Need = true | { k: "word"; w: string } | { k: "and" | "or"; of: Need[] };

const WORD_LEAF = /^[A-Za-z_$][\w$]*$/;

function patNeed(p: Pat): Need {
  const words = new Set<string>();
  const visit = (q: Pat): void => {
    if (q.mv || q.lit) return;
    const t = text(q.node);
    if (q.node.leaf && WORD_LEAF.test(t) && !t.startsWith("__mv")) words.add(t);
    for (const k of q.kids) visit(k);
  };
  visit(p);
  return and([...words].sort().map((w) => ({ k: "word", w })));
}

function and(of: Need[]): Need {
  const real = of.filter((n): n is Exclude<Need, true> => n !== true);
  return real.length === 0 ? true : real.length === 1 ? real[0]! : { k: "and", of: real };
}

function formulaNeed(f: Formula): Need {
  if (f.k === "pat") return patNeed(f.pat);
  if (f.k === "all") return and(f.pos.map(formulaNeed));
  const of = f.of.map(formulaNeed);
  if (of.some((n) => n === true)) return true;
  return of.length === 1 ? of[0]! : { k: "or", of };
}

/**
 * Words a where regex of the form ^word$ or ^(word|word|...)$ requires: the bound code is one of them, and bound code
 * is a slice of the file. true for any other regex (and for case-insensitive ones).
 */
function whereNeed(source: string): Need {
  const m = /^\^(?:\(((?:[\w]|\\\$)+(?:\|(?:[\w]|\\\$)+)*)\)|((?:[\w]|\\\$)+))\$$/.exec(source);
  if (!m) return true;
  const words = (m[1] ?? m[2]!).split("|").map((w) => w.replace(/\\\$/g, "$"));
  return words.length === 1 ? { k: "word", w: words[0]! } : { k: "or", of: words.map((w) => ({ k: "word", w })) };
}

export function satisfies(need: Need, src: string): boolean {
  if (need === true) return true;
  if (need.k === "word") return src.includes(need.w);
  return need.k === "and" ? need.of.every((n) => satisfies(n, src)) : need.of.some((n) => satisfies(n, src));
}

// --- matching ---------------------------------------------------------------------------------------------------

type Binds = ReadonlyMap<string, readonly GNode[]>;
const NO_BINDS: Binds = new Map();

function spanText(nodes: readonly GNode[]): string {
  return nodes.length === 0 ? "" : nodes[0]!.src.slice(nodes[0]!.start, nodes[nodes.length - 1]!.end);
}

function bind(name: string, nodes: readonly GNode[], b: Binds): Binds | null {
  if (name === "" || name === "_") return b;
  const had = b.get(name);
  if (had) return collapse(spanText(had)) === collapse(spanText(nodes)) ? b : null;
  return new Map(b).set(name, nodes);
}

function leafText(n: GNode): string {
  if (n.ts && ts.isStringLiteral(n.ts)) return JSON.stringify(n.ts.text);
  const t = text(n);
  const q = /^([A-Za-z]*)('''|"""|'|")$/.exec(t);
  return q ? `${q[1]!.toLowerCase()}"` : t;
}

/** Children of t to match against p's: children in fields p leaves out are skipped, with the tokens around them. */
function relevantKids(p: Pat, t: GNode): GNode[] {
  const kids = t.kids;
  const skipped = kids.map((k) => (k.field !== null && !p.fields.has(k.field)) || (OPTIONAL_KINDS.has(k.kind) && !p.kinds.has(k.kind)));
  if (!skipped.includes(true)) return kids;
  return kids.filter((k, i) => {
    if (skipped[i]) return false;
    const besideSkipped = skipped[i - 1] === true || skipped[i + 1] === true;
    return !(besideSkipped && !k.named && k.field === null && !p.kinds.has(k.kind));
  });
}
/** Unfielded tree-sitter children a pattern may leave out. */
const OPTIONAL_KINDS = new Set(["modifiers", "decorator", "annotation", "marker_annotation"]);

function matchNode(p: Pat, t: GNode, b: Binds): Binds | null {
  if (p.mv) return bind(p.mv.name, [t], b);
  if (p.lit) return t.lit && t.lit.family === p.lit.family && t.lit.prefix === p.lit.prefix ? bind(p.lit.name, [t], b) : null;
  if (p.node.kind !== t.kind) return null;
  if (p.node.leaf) return t.leaf && leafText(p.node) === leafText(t) ? b : null;
  return matchSeq(p.kids, relevantKids(p, t), 0, 0, b);
}

function matchSeq(ps: readonly Pat[], ts_: readonly GNode[], i: number, j: number, b: Binds): Binds | null {
  if (i === ps.length) return j === ts_.length ? b : null;
  const p = ps[i]!;
  if (p.mv?.seq) {
    for (let k = j; k <= ts_.length; k++) {
      const b2 = bind(p.mv.name, ts_.slice(j, k), b);
      const r = b2 && matchSeq(ps, ts_, i + 1, k, b2);
      if (r) return r;
    }
    return null;
  }
  if (j === ts_.length) return null;
  const b2 = matchNode(p, ts_[j]!, b);
  return b2 && matchSeq(ps, ts_, i + 1, j + 1, b2);
}

function matchAt(f: Formula, t: GNode, b: Binds): Binds | null {
  switch (f.k) {
    case "pat":
      return matchNode(f.pat, t, b);
    case "any":
      for (const x of f.of) {
        const r = matchAt(x, t, b);
        if (r) return r;
      }
      return null;
    case "all": {
      let cur: Binds | null = b;
      for (const x of f.pos) if (!(cur = matchAt(x, t, cur))) return null;
      return f.neg.some((x) => matchAt(x, t, cur!) !== null) ? null : cur;
    }
  }
}

// --- rules ------------------------------------------------------------------------------------------------------

interface Where {
  name: string;
  regex: RegExp | null;
  type: RegExp | null;
}

export interface CompiledRule {
  rule: PatternRule;
  formula: Formula;
  kinds: Set<string> | null;
  inside: Formula | null;
  notInside: Formula | null;
  where: Where[];
  redact: Set<string>;
  /** Words a file must contain to hold a match: the main formula's and the inside formula's. */
  need: Need;
}

const bare = (name: string): string => name.replace(/^\$/, "");

export function compilePatternRule(rule: PatternRule, grammars: Grammars): CompiledRule {
  const where = `pattern rule ${rule.id} (${rule.language})`;
  const main: PatternFormula = rule.pattern ?? (rule.any ? { any: rule.any } : { all: rule.all! });
  const names = new Set<string>();
  formulaNames(main, names);
  if (rule.inside !== undefined) formulaNames(rule.inside, names);
  for (const n of [...Object.keys(rule.where), ...rule.redact]) {
    if (!names.has(bare(n))) throw new Error(`${where}: ${n} is not a metavariable of pattern or inside`);
  }
  const formula = compileFormula(main, rule.language, grammars, where);
  const inside = rule.inside === undefined ? null : compileFormula(rule.inside, rule.language, grammars, where);
  return {
    rule,
    formula,
    kinds: rootKinds(formula),
    inside,
    // a where clause holds for every match, so the words its regex names are needed too
    need: and([formulaNeed(formula), inside === null ? true : formulaNeed(inside), ...Object.values(rule.where).map((w) => (w.regex === undefined ? true : whereNeed(w.regex)))]),
    notInside: rule.notInside === undefined ? null : compileFormula(rule.notInside, rule.language, grammars, where),
    // regexes first: they are cheap and rule out most candidates before a type lookup
    where: Object.entries(rule.where)
      .map(([n, w]) => ({ name: bare(n), regex: w.regex === undefined ? null : whereRegex(w.regex), type: w.type === undefined ? null : whereRegex(w.type) }))
      .sort((a, b) => Number(a.type !== null) - Number(b.type !== null)),
    redact: new Set(rule.redact.map(bare)),
  };
}

/** Type of the code a metavariable bound, as the TS checker or the scope resolver names it; null when unknown. */
type TypeOf = (nodes: readonly GNode[]) => string | null;

interface PatternMatch {
  start: GNode;
  binds: Binds;
}

/** Matches of a rule in one parsed file, in source order. */
function matches(r: CompiledRule, tree: Tree, typeOf: TypeOf): PatternMatch[] {
  const whereOk = (b: Binds): boolean =>
    r.where.every((w) => {
      const nodes = b.get(w.name);
      if (!nodes) return false;
      if (w.regex && !w.regex.test(spanText(nodes))) return false;
      if (w.type) {
        const t = typeOf(nodes);
        if (t === null || !w.type.test(t)) return false;
      }
      return true;
    });
  const out: PatternMatch[] = [];
  const seen = new Set<string>();
  for (const n of tree.nodes) {
    if (r.kinds !== null && !r.kinds.has(n.kind)) continue;
    const b = matchAt(r.formula, n, NO_BINDS);
    if (!b) continue;
    let ok: Binds | null = null;
    let excluded = false;
    if (r.notInside) for (let a: GNode | null = n; a && !excluded; a = a.parent) excluded = matchAt(r.notInside, a, b) !== null;
    if (excluded) continue;
    if (r.inside) {
      for (let a: GNode | null = n; a && !ok; a = a.parent) {
        const b2 = matchAt(r.inside, a, b);
        if (b2 && whereOk(b2)) ok = b2;
      }
    } else if (whereOk(b)) ok = b;
    const key = `${n.start}:${n.end}`;
    if (!ok || seen.has(key)) continue;
    seen.add(key);
    out.push({ start: n, binds: ok });
  }
  return out;
}

/** Rule language and file language: TS and JS rules apply to both (one parser). */
function applies(ruleLang: Language, fileLang: Language): boolean {
  return ruleLang === fileLang || (isTypeScriptFamily(ruleLang) && isTypeScriptFamily(fileLang));
}

const PATTERN_CAVEAT = "structural match on the parse tree: no data flow; type constraints come from the TS checker or the scope resolver";

/**
 * Findings of the built-in pattern pack and the patterns of .skim-rules.yaml (rule ids pattern:<id>) over the
 * indexed files. Every rule is compiled first, so a pattern that does not parse fails the run whatever the files.
 * A file's findings are cached under its content hash, or its Merkle hash when a rule for its language constrains a
 * type (types come from the files it imports); a cached file is neither read nor parsed.
 */
export async function patternFindings(ws: Workspace, store: Store, source: SourceView, config: RulesConfig): Promise<PhaseFindings> {
  const rules = [...(config.builtinPatterns ? BUILTIN_PATTERNS : []), ...config.patterns];
  if (rules.length === 0) return { findings: [], analyzed: [] };
  const files = store.listFiles().filter((f) => rules.some((r) => applies(r.language, f.language)));
  const langs = new Set<SyntaxLanguage>();
  for (const l of [...rules.map((r) => r.language), ...files.map((f) => f.language)]) if (isSyntaxLanguage(l)) langs.add(l);
  const grammars = await loadGrammars(langs);
  const compiled = rules.map((r) => compilePatternRule(r, grammars));
  const cache = new CheckCache<FindingFact>(store, "pattern", [rules, ts.version, GRAMMAR_VERSION]);
  const syntaxProjects = new Map<string, SyntaxProject>();
  const syntaxProject = (file: string): SyntaxProject | null => {
    const wp = ws.projectOf(file);
    if (!wp) return null;
    let sp = syntaxProjects.get(wp.name);
    if (!sp) {
      sp = new SyntaxProject(wp.prefix, discoverFiles(ws, wp).map((f) => wp.prefix + f), (f) => ws.absPath(f), grammars, compileCatalog(config));
      syntaxProjects.set(wp.name, sp);
    }
    return sp;
  };
  const out: FindingFact[] = [];
  for (const f of files) {
    const own = compiled.filter((c) => applies(c.rule.language, f.language));
    if (own.length === 0) continue;
    const typed = own.some((c) => c.where.some((w) => w.type !== null));
    const hash = typed ? f.merkleHash : f.contentHash;
    const cached = cache.get(f.path, hash);
    if (cached) {
      out.push(...cached);
      continue;
    }
    const isTs = isTypeScriptFamily(f.language);
    const path = ws.absPath(f.path);
    const src = await Bun.file(path).text();
    // a rule whose required words the file lacks cannot match in it: a file no rule can match is not parsed
    const live = own.filter((c) => satisfies(c.need, src));
    const found: FindingFact[] = [];
    if (live.length === 0) {
      cache.set(f.path, hash, found);
      continue;
    }
    let tree: Tree;
    let typeOf: TypeOf;
    if (isTs && !typed) {
      // without a type constraint the checker is not needed: a standalone parse, garbage after this file, keeps
      // the child arrays getChildren caches per node out of the long-lived program
      tree = fromTs(ts.createSourceFile(path, src, ts.ScriptTarget.Latest, true));
      typeOf = () => null;
    } else if (isTs) {
      const project = source.loaded(f.path);
      tree = fromTs(project.sourceFile(f.path));
      typeOf = (nodes) => {
        const n = nodes.length === 1 ? nodes[0]!.ts : null;
        if (!n) return null;
        const checker = project.checker(f.path);
        return checker.typeToString(checker.getTypeAtLocation(n));
      };
    } else if (isSyntaxLanguage(f.language)) {
      const lang = f.language;
      tree = parseSyntax(grammars, lang, src).tree;
      typeOf = (nodes) => (nodes.length === 0 ? null : (syntaxProject(f.path)?.typeAt(f.path, nodes[0]!.start, nodes[nodes.length - 1]!.end) ?? null));
    } else continue;
    for (const c of live) for (const m of matches(c, tree, typeOf)) found.push(finding(c, f.path, isTs, m));
    cache.set(f.path, hash, found);
    out.push(...found);
  }
  cache.save();
  return { findings: out, analyzed: cache.analyzed };
}

function finding(c: CompiledRule, file: string, isTs: boolean, m: PatternMatch): FindingFact {
  const { rule } = c;
  const ruleId = `pattern:${rule.id}`;
  const location = { file, startLine: m.start.line, endLine: m.start.endLine };
  const raw = (name: string) => spanText(m.binds.get(name)!);
  const show = (name: string) => (c.redact.has(name) ? redact(raw(name)) : cut(collapse(raw(name)), 80));
  let matched = text(m.start);
  for (const name of c.redact) if (m.binds.has(name) && raw(name) !== "") matched = matched.split(raw(name)).join(redact(raw(name)));
  const bindings = Object.fromEntries([...m.binds.keys()].sort().map((name) => [name, c.redact.has(name) ? redact(raw(name)) : cut(collapse(raw(name)), 200)]));
  const typed = c.where.some((w) => w.type !== null);
  return {
    id: findingId(ruleId, location, [`col:${m.start.col}`]),
    ruleId,
    severity: rule.severity,
    message: rule.message.replace(/\$([A-Z_][A-Z0-9_]*)/g, (all, name: string) => (m.binds.has(name) ? show(name) : all)),
    location,
    evidence: {
      rule: rule.id,
      language: rule.language,
      match: { text: cut(collapse(matched), 200), at: `${file}:${m.start.line}:${m.start.col}` },
      bindings,
      provenance: { source: isTs ? (typed ? "type" : "ast") : typed ? "scope" : "syntax", confidence: rule.confidence, detail: PATTERN_CAVEAT },
    },
  };
}
