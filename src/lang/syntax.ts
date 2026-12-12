import { readFileSync } from "node:fs";
import type { Node } from "@vscode/tree-sitter-wasm";
import {
  DYNAMIC_MEMBER_ACCESS,
  MODULE_NAME,
  moduleId,
  sha256,
  symbolId,
  type DependencyType,
  type EdgeFact,
  type EdgeKind,
  type EffectFact,
  type EntryPointFact,
  type Range,
  type RefFact,
  type RefKind,
  type SymbolFact,
  type SymbolKind,
} from "../model.ts";
import { sortBy } from "../sort.ts";
import { argsOf, decoratorOf, type Arg } from "./args.ts";
import { matchEffect, matchEntries, type Catalog, type EntryMatch, type EntryView } from "./catalog.ts";
import { languageOf, type SyntaxLanguage } from "./registry.ts";
import { collectOccurrences, fieldDecls, type Occurrence } from "./occurrences.ts";
import { analyzeScopes, exprOf, IMPLICIT_THIS, type DefScope, type Expr, type FileScopes, type Local, type TypeRef } from "./scope.ts";
import { SPECS, type LanguageSpec } from "./specs.ts";
import type { Grammars } from "./treesitter.ts";
import type { LspSite } from "../lsp/backend.ts";

/**
 * Confidence of call edges from the scope resolver (provenance "scope"): through a declared or inferred
 * type, through the class hierarchy, through an interface/trait/abstract member (dispatched to
 * implementations at query time via "overrides" edges), and by bare name when exactly one candidate exists.
 * A call with several same-name candidates and no type evidence becomes "unresolved:<name>".
 */
export const TYPED_CONFIDENCE = 0.85;
const HIERARCHY_CONFIDENCE = 0.75;
export const DISPATCH_CONFIDENCE = 0.7;
export const NAME_CONFIDENCE = 0.6;
const UNRESOLVED_CONFIDENCE = 0.3;
/** Effects and entry points matched by file-level imports only (no scope evidence for the receiver). */
const SYNTAX_CONFIDENCE = 0.6;
/** Bound on nested type inference (call results, field initializers). */
const MAX_INFER_DEPTH = 8;
/** Confidence of an import resolved from its literal path. */
const IMPORT_CONFIDENCE = 0.9;
/** Confidence of an effect or entry point matched by name in a file that imports the matched module. */
const IMPORTED_MATCH_CONFIDENCE = 0.8;
/** Python builtins that access an attribute by a computed name. */
const DYNAMIC_ATTR = new Set(["getattr", "setattr", "hasattr", "delattr"]);

interface Def extends DefScope {
  qualified: string;
  name: string;
  kind: SymbolKind;
  range: Range;
  start: number;
  end: number;
  exported: boolean;
  signature: string;
  bodyHash: string;
  /** Qualified name of the class whose member this is, for calls through self/this. */
  owner: string | null;
  /** Python decorators, Java and Kotlin annotations and C# attributes, in source order. */
  decorators: { name: string; args: Arg[] }[];
}

/** What an imported local name refers to. */
type Binding =
  | { kind: "module"; files: string[]; ext: string | null }
  | { kind: "name"; files: string[]; name: string; ext: string | null };

interface Import {
  line: number;
  specifier: string;
  /** Resolved project files. */
  files: string[];
  /** External module when nothing in the project matched. */
  ext: string | null;
  bindings: [string, Binding][];
  /** True when every top-level name of the files is visible (wildcards, C includes, Ruby require). */
  star: boolean;
}

interface Call {
  line: number;
  startCol: number;
  /** 0-based line and UTF-16 column of the called name (an LSP position). */
  nameLine: number;
  nameCol: number;
  /** Start index of the call, for scope lookups. */
  pos: number;
  callee: string;
  receiver: string | null;
  /** The receiver as a typed expression; null with opaque set when a receiver exists but is not modeled. */
  recv: Expr | null;
  opaque: boolean;
  isNew: boolean;
  /** Index of the innermost definition containing the call, or -1 for module level. */
  def: number;
  range: Range;
  args: Arg[];
}

/** A field of a class or struct, recorded as a symbol of kind "field". */
interface FieldDef {
  qualified: string;
  name: string;
  /** Qualified name of the declaring class or struct. */
  owner: string;
  range: Range;
  exported: boolean;
  signature: string;
  bodyHash: string;
  /** Field annotations and attributes. */
  decorators: string[];
}

/** Everything one parse of a file yields; the tree itself is freed right after. */
interface ParsedFile {
  file: string;
  lang: SyntaxLanguage;
  lines: number;
  lastCol: number;
  defs: Def[];
  fields: FieldDef[];
  occurrences: Occurrence[];
  imports: Import[];
  calls: Call[];
  scopes: FileScopes;
  localsByName: Map<string, Local[]>;
  bindings: Map<string, Binding>;
  /** Lua: the name of the table the file returns (return M), whose members require() callers reach. */
  moduleTable: string | null;
}

/** A project class or type (class, struct, interface, trait, module-like container) in a file. */
interface ClassRef {
  file: string;
  def: Def;
}

/**
 * Definitions of every file of one package (a directory's files of one extension, see PACKAGE_EXT) by name,
 * each list in file then source order, so a lookup among a file's package siblings is one map access.
 */
interface PackageIndex {
  /** Classes by name. */
  classes: Map<string, ClassRef[]>;
  /** Definitions by qualified name, a repeated one (name@line) under its name. */
  qualified: Map<string, ClassRef[]>;
  /** Methods by name. */
  methods: Map<string, ClassRef[]>;
  /** Methods by owner (qualified class name). */
  byOwner: Map<string, ClassRef[]>;
  /** Files with a module-level variable, by its name. */
  globals: Map<string, string[]>;
}

/** What an expression evaluates to, as far as scope analysis can tell, with the confidence of that inference. */
type Val =
  | { k: "class"; ref: ClassRef; static: boolean; conf: number }
  /** An external module path (value false) or a value of an external type; type null when unknown. */
  | { k: "ext"; module: string; type: string | null; value: boolean; conf: number }
  | { k: "module"; files: string[]; ext: string | null };

interface Target {
  id: string;
  kind: SymbolKind;
}

/** A call site as the resolver sees it (a recorded call, a handler reference or a nested call expression). */
interface Site {
  recv: Expr | null;
  opaque: boolean;
  name: string;
  pos: number;
  args: number;
  isNew: boolean;
}

interface Resolution {
  targets: Target[];
  /** Project definitions behind targets, for typing the call's result. */
  hits: ClassRef[];
  confidence: number;
  detail: string;
  /** External module of the receiver or callee when scope analysis bound it (for the effect catalog). */
  module: string | null;
  /** Declared type name of the receiver when known (for the effect catalog's receiver patterns). */
  receiverType?: string;
  /** Several same-name candidates without type evidence. */
  ambiguous: boolean;
}

const NONE: Resolution = { targets: [], hits: [], confidence: 0, detail: "", module: null, ambiguous: false };

interface SyntaxFacts {
  symbols: SymbolFact[];
  edges: EdgeFact[];
  effects: EffectFact[];
  entryPoints: EntryPointFact[];
  refs: RefFact[];
  /** Call sites left unresolved or below the typed confidence, for the opt-in LSP backend. */
  lspSites: LspSite[];
}

const RECEIVER_FIELDS = ["object", "operand", "value", "argument", "expression", "receiver", "scope", "path"];
const COMMENT = /comment/;

function rangeOf(n: Node): Range {
  return { startLine: n.startPosition.row + 1, startCol: n.startPosition.column + 1, endLine: n.endPosition.row + 1, endCol: n.endPosition.column + 1 };
}

function collapse(text: string): string {
  return text.replace(/\s+/g, " ").trim();
}

function stringContent(n: Node | null | undefined): string | null {
  if (!n) return null;
  if (/string_content|string_fragment/.test(n.type)) return n.text;
  if (/^(string|string_literal|interpreted_string_literal|raw_string_literal|encapsed_string|system_lib_string)$/.test(n.type)) {
    const inner = n.namedChildren.find((c) => c !== null && /content|fragment/.test(c.type));
    return inner ? inner.text : n.text.replace(/^[<"'`]|[>"'`]$/g, "");
  }
  for (const c of n.namedChildren) {
    const s = stringContent(c);
    if (s !== null) return s;
  }
  return null;
}

/** The identifier of a Lua file's top-level return statement (return M), or null. */
function luaModuleTable(root: Node): string | null {
  const ret = root.namedChildren.find((c) => c?.type === "return_statement");
  const value = ret?.namedChildren.find((c) => c?.type === "expression_list")?.namedChildren[0];
  return value?.type === "identifier" ? value.text : null;
}

function normalizePath(path: string): string | null {
  const out: string[] = [];
  for (const seg of path.split("/")) {
    if (seg === "" || seg === ".") continue;
    if (seg === "..") {
      if (out.length === 0) return null;
      out.pop();
    } else out.push(seg);
  }
  return out.join("/");
}

/**
 * Syntax-level facts of the tree-sitter languages of one workspace project: symbols, imports resolved
 * to project files from their literal paths, and calls resolved through lexical scopes, declared or
 * inferred types and the class hierarchy (see scope.ts). Files are parsed once and cached.
 */
export class SyntaxProject {
  private readonly parsed = new Map<string, ParsedFile>();
  private readonly fileSet: Set<string>;
  private readonly layout: PackageLayout;
  /** Files and directories by their last path segment, for suffix matches. */
  private readonly filesByBase = new Map<string, string[]>();
  private readonly dirsByBase = new Map<string, string[]>();
  private readonly packages = new Map<string, PackageIndex>();
  private readonly deps = new Map<string, readonly string[]>();
  private readonly goModules = new Map<string, { dir: string; module: string } | null>();

  /**
   * @param prefix logical path prefix of the project ("" or "<name>/")
   * @param files logical paths of every discovered file of the project (all languages)
   * @param absPath absolute path of a logical path
   */
  constructor(
    private readonly prefix: string,
    files: readonly string[],
    private readonly absPath: (file: string) => string,
    private readonly grammars: Grammars,
    private readonly catalog: Catalog,
  ) {
    this.fileSet = new Set(files);
    this.layout = new PackageLayout(files);
    for (const d of this.layout.dirs()) push(this.dirsByBase, d.slice(d.lastIndexOf("/") + 1), d);
    for (const f of [...files].sort()) push(this.filesByBase, f.slice(f.lastIndexOf("/") + 1), f);
  }

  private file(file: string): ParsedFile {
    let p = this.parsed.get(file);
    if (!p) {
      p = this.parse(file);
      this.parsed.set(file, p);
    }
    return p;
  }

  /**
   * Type of the expression spanning [start, end) (tree-sitter indexes) in a file, as the scope resolver infers it:
   * a project class by its qualified name, an external type as module.Type (or the module for a value of unknown
   * type); null when nothing is inferred.
   */
  typeAt(file: string, start: number, end: number): string | null {
    const p = this.file(file);
    const tree = this.grammars.parse(p.lang, readFileSync(this.absPath(file), "utf8"));
    try {
      const n = tree.rootNode.namedDescendantForIndex(start, end);
      const e = n && n.startIndex === start && n.endIndex === end ? exprOf(p.lang, n, SPECS[p.lang].selfNames) : null;
      const v = e ? this.typeOf(p, e, 0) : null;
      if (v?.k === "class") return v.ref.def.qualified;
      if (v?.k === "ext") return v.type === null ? v.module : `${v.module}.${v.type}`;
      return null;
    } finally {
      tree.delete();
    }
  }

  /** Project files a file depends on: resolved imports plus same-package files (Go, Java). */
  dependencies(file: string): readonly string[] {
    let deps = this.deps.get(file);
    if (!deps) {
      deps = [...new Set([...this.importedFiles(file), ...this.packageSiblings({ file, lang: languageOf(file) as SyntaxLanguage })])].sort();
      this.deps.set(file, deps);
    }
    return deps;
  }

  /** Sorted project files a file's imports resolve to (parses the file). */
  importedFiles(file: string): string[] {
    const out = new Set(this.file(file).imports.flatMap((i) => i.files));
    out.delete(file);
    return [...out].sort();
  }


  facts(file: string): SyntaxFacts {
    const p = this.file(file);
    const mod = moduleId(file);
    const symbols: SymbolFact[] = [
      {
        id: mod,
        kind: "module",
        name: MODULE_NAME,
        file,
        range: { startLine: 1, startCol: 1, endLine: p.lines, endCol: p.lastCol },
        exported: false,
        signature: "",
        bodyHash: "",
        decorators: [],
      },
      ...p.defs.map((d) => ({ id: symbolId(file, d.qualified), kind: d.kind, name: d.name, file, range: d.range, exported: d.exported, signature: d.signature, bodyHash: d.bodyHash, decorators: d.decorators.map((x) => x.name) })),
      ...p.fields.map((f) => ({ id: symbolId(file, f.qualified), kind: "field" as const, name: f.name, file, range: f.range, exported: f.exported, signature: f.signature, bodyHash: f.bodyHash, decorators: f.decorators })),
    ];
    const edges = new Map<string, EdgeFact>();
    const add = (fromId: string, toId: string, kind: EdgeKind, line: number, confidence: number, detail: string, source: "syntax" | "scope" = "syntax") => {
      const key = `${fromId}|${toId}|${kind}|${line}`;
      if (!edges.has(key)) edges.set(key, { fromId, toId, kind, provenance: { source, file, startLine: line, endLine: line, confidence, detail } });
    };
    // dependency types: a project file is local; an external module or an unresolved import is unknown (no package manifest is read for these languages)
    const addImport = (toId: string, line: number, confidence: number, detail: string, type: DependencyType) => {
      const key = `${mod}|${toId}|imports|${line}`;
      if (!edges.has(key)) edges.set(key, { fromId: mod, toId, kind: "imports", dependencyTypes: [type], provenance: { source: "syntax", file, startLine: line, endLine: line, confidence, detail } });
    };
    for (const imp of p.imports) {
      for (const f of imp.files) addImport(moduleId(f), imp.line, IMPORT_CONFIDENCE, imp.specifier, "local");
      if (imp.files.length === 0) {
        if (imp.ext !== null) addImport(`ext:${imp.ext}#${MODULE_NAME}`, imp.line, IMPORT_CONFIDENCE, `${imp.specifier} (external)`, "unknown");
        else addImport(`unresolved:${imp.specifier}`, imp.line, 0.5, `unresolved ${imp.specifier}`, "unknown");
      }
    }
    const resolutions = p.calls.map((call) => this.resolve(p, siteOf(call)));
    const lspSites: LspSite[] = [];
    p.calls.forEach((call, i) => {
      const fromId = call.def < 0 ? mod : symbolId(file, p.defs[call.def]!.qualified);
      const r = resolutions[i]!;
      const replaces: LspSite["replaces"] = [];
      if (r.ambiguous) {
        add(fromId, `unresolved:${call.callee}`, "calls", call.line, UNRESOLVED_CONFIDENCE, r.detail, "scope");
        replaces.push({ toId: `unresolved:${call.callee}`, kind: "calls" });
      }
      for (const t of r.targets) {
        if (t.id === fromId) continue;
        const kind = call.isNew || t.kind === "class" ? "instantiates" : "calls";
        add(fromId, t.id, kind, call.line, r.confidence, r.detail, "scope");
        replaces.push({ toId: t.id, kind });
      }
      if (r.targets.length === 0 || r.confidence < TYPED_CONFIDENCE) lspSites.push({ file, fromId, line: call.line, nameLine: call.nameLine, nameCol: call.nameCol, replaces });
    });
    // an override edge may start in another file (a Go type of a dependency); its provenance file owns it
    for (const o of this.overrides(p)) add(o.fromId, o.toId, "overrides", o.line, o.confidence, o.detail, "scope");
    const { effects, entryPoints } = this.behavior(p, resolutions, (fromId, toId, kind, line, detail) => add(fromId, toId, kind, line, IMPORTED_MATCH_CONFIDENCE, detail));
    return {
      symbols: sortBy(symbols, (s) => [s.range.startLine, s.range.startCol, s.id]),
      edges: sortBy([...edges.values()], (e) => [e.fromId, e.toId, e.kind, e.provenance.startLine]),
      refs: this.refs(p, resolutions),
      effects,
      entryPoints,
      lspSites,
    };
  }

  // ------------------------------------------------------------------ effects and entry points

  /** Effects of calls and entry points of decorated definitions and registering calls, matched by the catalog. */
  private behavior(
    p: ParsedFile,
    resolutions: readonly Resolution[],
    addEdge: (fromId: string, toId: string, kind: EdgeKind, line: number, detail: string) => void,
  ): { effects: EffectFact[]; entryPoints: EntryPointFact[] } {
    const file = p.file;
    const mod = moduleId(file);
    const modules = [...new Set(p.imports.map((i) => i.ext).filter((e): e is string => e !== null))].sort();
    const effects = new Map<string, EffectFact>();
    const entries = new Map<string, EntryPointFact>();
    const idOf = (def: number) => (def < 0 ? mod : symbolId(file, p.defs[def]!.qualified));
    const addEntry = (symbol: string, m: EntryMatch, line: number, edgeFrom: string | null, confidence: number) => {
      const provenance = { source: "syntax" as const, file, startLine: line, endLine: line, confidence, detail: m.detail };
      const key = `${symbol}|${m.kind}|${m.detail}`;
      if (!entries.has(key)) entries.set(key, { symbolId: symbol, kind: m.kind, retryable: m.retryable, detail: m.detail, provenance });
      const edgeKind = m.kind === "queue" ? "consumes-queue" : m.kind === "cron" || m.kind === "cli" ? null : "handles-route";
      if (edgeFrom !== null && edgeKind !== null && edgeFrom !== symbol) addEdge(edgeFrom, symbol, edgeKind, line, m.detail);
    };

    p.calls.forEach((call, i) => {
      const fromId = idOf(call.def);
      const r = resolutions[i]!;
      // a call resolved through its receiver's type to a project member is not an external effect
      const projectCall = r.confidence >= DISPATCH_CONFIDENCE && r.targets.some((t) => !t.id.startsWith("ext:"));
      const receiverModule = r.module;
      const effect = projectCall
        ? null
        : matchEffect(this.catalog, { language: p.lang, callee: call.callee, receiver: call.receiver, receiverModule, receiverType: r.receiverType ?? null, modules, args: call.args });
      if (effect) {
        const scoped = receiverModule !== null;
        const gated = scoped ? TYPED_CONFIDENCE : modules.length > 0 ? IMPORTED_MATCH_CONFIDENCE : SYNTAX_CONFIDENCE;
        const key = [fromId, call.range.startLine, call.range.startCol, effect.kind, effect.target, effect.operation].join("|");
        if (!effects.has(key)) {
          effects.set(key, {
            symbolId: fromId,
            kind: effect.kind,
            target: effect.target,
            operation: effect.operation,
            idempotent: effect.idempotent,
            callSite: call.range,
            provenance: {
              source: scoped ? "scope" : "syntax",
              file,
              startLine: call.range.startLine,
              endLine: call.range.endLine,
              confidence: Math.min(effect.confidence, gated),
              detail: `${call.receiver === null ? "" : `${call.receiver}.`}${call.callee}${receiverModule === null ? "" : ` (${receiverModule})`}`,
            },
          });
        }
      }
      const name = call.receiver === null ? call.callee : `${call.receiver}.${call.callee}`;
      for (const m of matchEntries(this.catalog, "call", { language: p.lang, name, args: call.args, modules, classDecorators: [], target: "", on: "call" })) {
        const handlerArg = m.handler === undefined ? undefined : call.args.at(m.handler);
        const handlers = handlerArg?.ref
          ? this.resolve(p, { recv: dottedExpr(handlerArg.ref.receiver, call.pos), opaque: false, name: handlerArg.ref.name, pos: call.pos, args: 0, isNew: false })
              .targets.map((t) => t.id)
              .filter((id) => !id.startsWith("ext:"))
          : [];
        // an inline handler is not a symbol: the registering symbol stands for it
        if (handlers.length === 0) addEntry(fromId, m, call.range.startLine, null, SYNTAX_CONFIDENCE);
        for (const h of handlers) addEntry(h, m, call.range.startLine, fromId, IMPORTED_MATCH_CONFIDENCE);
      }
    });

    for (const d of p.defs) {
      if (d.decorators.length === 0) continue;
      const owner = d.owner === null ? undefined : p.defs.find((o) => o.qualified === d.owner);
      const id = symbolId(file, d.qualified);
      for (const dec of d.decorators) {
        const view: EntryView = { language: p.lang, name: dec.name, args: dec.args, modules, classDecorators: owner?.decorators ?? [], target: d.name, on: d.kind === "class" ? "class" : "function" };
        for (const m of matchEntries(this.catalog, "decorator", view)) addEntry(id, m, d.range.startLine, mod, IMPORTED_MATCH_CONFIDENCE);
      }
    }
    return {
      effects: sortBy([...effects.values()], (e) => [e.symbolId, e.callSite.startLine, e.callSite.startCol, e.kind, e.target, e.operation]),
      entryPoints: sortBy([...entries.values()], (e) => [e.symbolId, e.kind, e.detail]),
    };
  }


  // ------------------------------------------------------------------ parsing

  private parse(file: string): ParsedFile {
    const lang = languageOf(file) as SyntaxLanguage;
    const spec = SPECS[lang];
    const text = readFileSync(this.absPath(file), "utf8");
    const tree = this.grammars.parse(lang, text);
    try {
      const root = tree.rootNode;
      const { defs, nodes } = this.definitions(lang, spec, root);
      const fields = this.fieldDefs(lang, spec, root, defs);
      const scopes = analyzeScopes(lang, root, defs, nodes, spec.selfNames);
      const localsByName = new Map<string, Local[]>();
      for (const l of scopes.locals) {
        const list = localsByName.get(l.name);
        if (list) list.push(l);
        else localsByName.set(l.name, [l]);
      }
      const imports = this.imports(file, lang, spec, root);
      const bindings = new Map<string, Binding>();
      for (const imp of imports) for (const [local, b] of imp.bindings) bindings.set(local, b);
      const lines = text.split(/\r?\n/);
      return {
        file,
        lang,
        lines: lines.length,
        lastCol: (lines[lines.length - 1] ?? "").length + 1,
        defs,
        fields,
        occurrences: collectOccurrences(lang, root, spec.selfNames),
        imports,
        calls: this.calls(lang, spec, root, defs),
        scopes,
        localsByName,
        bindings,
        moduleTable: lang === "lua" ? luaModuleTable(root) : null,
      };
    } finally {
      tree.delete();
    }
  }

  private definitions(lang: SyntaxLanguage, spec: LanguageSpec, root: Node): { defs: Def[]; nodes: Node[] } {
    /** end: the end of the definition, past node when its body is a sibling (Dart). */
    interface Raw { node: Node; nameNode: Node; role: "class" | "function" | "container"; body: Node | null; end: number }
    const seen = new Set<string>();
    const raws: Raw[] = [];
    for (const m of this.grammars.query(lang, spec.definitions).matches(root)) {
      const node = m.captures.find((c) => c.name === "class" || c.name === "function" || c.name === "container");
      const nameNode = m.captures.find((c) => c.name === "name")?.node;
      if (!node || !nameNode) continue;
      const key = `${node.node.startIndex}:${node.node.endIndex}`;
      if (seen.has(key)) continue;
      seen.add(key);
      const body = m.captures.find((c) => c.name === "body")?.node ?? null;
      raws.push({ node: node.node, nameNode, role: node.name as Raw["role"], body, end: body?.endIndex ?? node.node.endIndex });
    }
    const sorted = sortBy(raws, (r) => [r.node.startIndex, -r.end]);
    const out: Def[] = [];
    const nodes: Node[] = [];
    const used = new Set<string>();
    // stack of enclosing raws with their qualified names
    const stack: { raw: Raw; qualified: string; role: Raw["role"] }[] = [];
    const defIndex = new Map<Raw, number>();
    for (const raw of sorted) {
      while (stack.length > 0 && stack[stack.length - 1]!.raw.end <= raw.node.startIndex) stack.pop();
      const parent = stack[stack.length - 1];
      // Lua names a table member M.f or M:f
      const segments = raw.nameNode.text.split(lang === "lua" ? /[.:]/ : /::|\\/).map((s) => s.trim()).filter((s) => s !== "");
      if (segments.length === 0) continue;
      let ownerType: string | null = null;
      if (lang === "go" && raw.node.type === "method_declaration") {
        const recv = raw.node.childForFieldName("receiver");
        const typeId = recv?.descendantsOfType("type_identifier")[0];
        if (typeId) ownerType = typeId.text;
      }
      const name = segments[segments.length - 1]!;
      const prefix = ownerType !== null ? [ownerType] : parent ? [parent.qualified] : [];
      let qualified = [...prefix, ...segments].join(".");
      if (raw.role === "container") {
        stack.push({ raw, qualified, role: "container" });
        continue;
      }
      const inClass = ownerType !== null || (parent !== undefined && parent.role !== "function") || segments.length > 1;
      const kind: SymbolKind = raw.role === "class" ? "class" : inClass ? "method" : "function";
      // the owner comes from the name before a repeated one (an overload) gets its @line suffix
      const owner = kind === "method" ? qualified.slice(0, qualified.length - name.length - 1) || null : null;
      if (used.has(qualified)) qualified = `${qualified}@${raw.node.startPosition.row + 1}`;
      used.add(qualified);
      const nestedInFunction = stack.some((s) => s.role === "function");
      const body = raw.node.childForFieldName(spec.bodyField);
      const head = body ? raw.node.text.slice(0, body.startIndex - raw.node.startIndex) : raw.body ? raw.node.text : raw.node.text.split("\n")[0]!;
      const range = rangeOf(raw.node);
      if (raw.body) Object.assign(range, { endLine: raw.body.endPosition.row + 1, endCol: raw.body.endPosition.column + 1 });
      defIndex.set(raw, out.length);
      nodes.push(raw.node);
      out.push({
        qualified,
        name,
        kind,
        range,
        start: raw.node.startIndex,
        end: raw.end,
        exported: !nestedInFunction && spec.exported(raw.node, name),
        signature: collapse(head).replace(/[{:]$/, "").trim().slice(0, 200),
        bodyHash: "",
        owner,
        decorators: this.decorators(raw.node),
        returns: null,
        returnExprs: [],
        abstract: false,
        params: 0,
        cls: null,
      });
      stack.push({ raw, qualified, role: raw.role });
    }
    // body hash: leaf tokens without comments, direct nested definitions replaced by their kind
    for (const raw of sorted) {
      const i = defIndex.get(raw);
      if (i === undefined) continue;
      const d = out[i]!;
      const nested = out.filter((o) => o !== d && o.start >= d.start && o.end <= d.end);
      const tokens: string[] = [];
      const walk = (n: Node): void => {
        if (COMMENT.test(n.type)) return;
        // the walk reaches outer definitions first, so only direct children become placeholders
        const inner = nested.find((o) => o.start === n.startIndex && o.end === n.endIndex);
        if (inner) {
          tokens.push(`<${inner.kind}>`);
          return;
        }
        if (n.childCount === 0) {
          tokens.push(n.text);
          return;
        }
        for (const c of n.children) if (c) walk(c);
      };
      walk(raw.node);
      if (raw.body) walk(raw.body);
      d.bodyHash = sha256(tokens.join(" "));
    }
    return { defs: out, nodes };
  }

  /** Fields (see fieldDecls), qualified by their class or struct; a Ruby instance variable is named without its @. */
  private fieldDefs(lang: SyntaxLanguage, spec: LanguageSpec, root: Node, defs: readonly Def[]): FieldDef[] {
    const used = new Set(defs.map((d) => d.qualified));
    const out: FieldDef[] = [];
    for (const { name: nameNode, decl } of fieldDecls(lang, root)) {
      let owner: Def | null = null;
      for (const d of defs) if (d.kind === "class" && d.start <= decl.startIndex && decl.endIndex <= d.end && (!owner || d.end - d.start <= owner.end - owner.start)) owner = d;
      if (!owner) continue;
      const name = nameNode.text.replace(/^@/, "");
      let qualified = `${owner.qualified}.${name}`;
      if (used.has(qualified)) qualified = `${qualified}@${decl.startPosition.row + 1}`;
      used.add(qualified);
      const text = collapse(decl.text);
      out.push({
        qualified,
        name,
        owner: owner.qualified,
        range: rangeOf(decl),
        exported: spec.exported(decl, name),
        signature: text.replace(/;$/, "").slice(0, 200),
        bodyHash: sha256(text),
        decorators: this.decorators(decl).map((d) => d.name),
      });
    }
    return out;
  }

  /** Python decorators (on the enclosing decorated_definition), Java and Kotlin annotations (in the modifiers), C# attributes. */
  private decorators(node: Node): { name: string; args: Arg[] }[] {
    const holders = node.parent?.type === "decorated_definition" ? [node.parent] : node.namedChildren.filter((c): c is Node => c !== null && (c.type === "modifiers" || c.type === "attribute_list"));
    return holders.flatMap((h) => h.namedChildren.map((c) => (c ? decoratorOf(c) : null)).filter((d): d is { name: string; args: Arg[] } => d !== null));
  }

  private calls(lang: SyntaxLanguage, spec: LanguageSpec, root: Node, defs: readonly Def[]): Call[] {
    const out: Call[] = [];
    const seen = new Set<string>();
    const query = this.grammars.query(lang, spec.calls);
    const capturesReceiver = query.captureNames.includes("receiver");
    for (const m of query.matches(root)) {
      const call = m.captures.find((c) => c.name === "call")?.node;
      const callee = m.captures.find((c) => c.name === "callee")?.node;
      if (!call || !callee || spec.isCall?.(call) === false) continue;
      const key = `${call.startIndex}:${callee.startIndex}`;
      if (seen.has(key)) continue;
      seen.add(key);
      const parent = callee.parent;
      let receiver: Node | null = null;
      if (capturesReceiver) {
        receiver = m.captures.find((c) => c.name === "receiver")?.node ?? null;
      } else if (parent && !parent.equals(call)) {
        for (const f of RECEIVER_FIELDS) {
          const r = parent.childForFieldName(f);
          if (r && !r.equals(callee)) {
            receiver = r;
            break;
          }
        }
      } else if (parent) {
        for (const f of ["object", "receiver", "scope"]) {
          const r = parent.childForFieldName(f);
          if (r && !r.equals(callee)) {
            receiver = r;
            break;
          }
        }
      }
      let def = -1;
      for (let i = 0; i < defs.length; i++) {
        const d = defs[i]!;
        if (d.start <= call.startIndex && call.endIndex <= d.end && (def < 0 || d.end - d.start <= defs[def]!.end - defs[def]!.start)) def = i;
      }
      const calleeText = callee.text.split(/::|\\/).pop()!;
      const recv = receiver ? exprOf(lang, receiver, spec.selfNames) : null;
      // a Dart call node is the argument selector after the called name: the call starts at the receiver or name
      const range = rangeOf(call);
      const first = receiver && receiver.startIndex < callee.startIndex ? receiver : callee;
      if (first.startIndex < call.startIndex) Object.assign(range, { startLine: first.startPosition.row + 1, startCol: first.startPosition.column + 1 });
      out.push({
        line: range.startLine,
        startCol: range.startCol,
        pos: call.startIndex,
        nameLine: callee.endPosition.row,
        nameCol: Math.max(0, callee.endPosition.column - calleeText.length),
        callee: calleeText,
        receiver: receiver ? collapse(receiver.text) : null,
        recv,
        opaque: receiver !== null && recv === null,
        isNew: m.captures.some((c) => c.name === "new"),
        def,
        range,
        args: argsOf(m.captures.find((c) => c.name === "args")?.node ?? call.childForFieldName("arguments")),
      });
    }
    return sortBy(out, (c) => [c.line, c.startCol, c.callee]);
  }

  // ------------------------------------------------------------------ imports

  private imports(file: string, lang: SyntaxLanguage, spec: LanguageSpec, root: Node): Import[] {
    const out: Import[] = [];
    for (const c of this.grammars.query(lang, spec.imports).captures(root)) {
      const n = c.node;
      const line = n.startPosition.row + 1;
      switch (lang) {
        case "python":
          out.push(...this.pythonImport(file, n, line));
          break;
        case "go":
          out.push(this.goImport(file, n, line));
          break;
        case "java":
          out.push(this.javaImport(n, line));
          break;
        case "rust":
          out.push(...this.rustImport(file, n, line));
          break;
        case "ruby": {
          const method = n.childForFieldName("method")?.text;
          if (method !== "require" && method !== "require_relative" && method !== "load") break;
          const spec = stringContent(n.childForFieldName("arguments"));
          if (spec === null) break;
          const files =
            method === "require"
              ? this.firstExisting([`${this.prefix}lib/${spec}.rb`, `${this.prefix}${spec}.rb`, `${this.prefix}lib/${spec}`])
              : this.firstExisting(this.relative(file, spec, [".rb", ""]));
          out.push({ line, specifier: spec, files, ext: files.length === 0 && method === "require" ? spec : null, bindings: [], star: true });
          break;
        }
        case "php":
          out.push(...this.phpImport(file, n, line));
          break;
        case "csharp":
          out.push(this.namespaceImport(n.text.replace(/^\s*(global\s+)?using\s+(static\s+)?/, "").replace(/;\s*$/, ""), ".cs", line));
          break;
        case "cpp":
        case "c": {
          const path = n.childForFieldName("path");
          if (!path) break;
          const spec = stringContent(path) ?? path.text;
          if (path.type === "system_lib_string") {
            out.push({ line, specifier: spec, files: [], ext: spec, bindings: [], star: true });
            break;
          }
          const files = this.firstExisting([...this.relative(file, spec, [""]), `${this.prefix}${spec}`, `${this.prefix}include/${spec}`]);
          const found = files.length > 0 ? files : this.suffixMatch(spec);
          // a header declares what the source file beside it defines: repo.h -> repo.c, repo.cpp
          const sources = found.flatMap((h) => {
            const stem = h.replace(/\.(h|hh|hpp|hxx)$/, "");
            return stem === h ? [] : this.firstExisting([".c", ".cc", ".cpp", ".cxx"].map((e) => stem + e)).filter((s) => s !== file);
          });
          out.push({ line, specifier: spec, files: [...found, ...sources], ext: found.length === 0 ? spec : null, bindings: [], star: true });
          break;
        }
        case "bash": {
          const name = n.childForFieldName("name")?.text;
          if (name !== "source" && name !== ".") break;
          const arg = n.childForFieldName("argument");
          const spec = arg ? (stringContent(arg) ?? arg.text) : null;
          if (!spec) break;
          const files = this.firstExisting([...this.relative(file, spec, [""]), `${this.prefix}${spec.replace(/^\.\//, "")}`]);
          out.push({ line, specifier: spec, files, ext: null, bindings: [], star: true });
          break;
        }
        case "kotlin": {
          const path = n.namedChildren.find((c) => c?.type === "identifier")?.text.replace(/\s+/g, "");
          if (!path) break;
          const alias = n.namedChildren.find((c) => c?.type === "import_alias")?.namedChildren.at(-1)?.text ?? null;
          out.push(this.packagedImport(path, alias, n.namedChildren.some((c) => c?.type === "wildcard_import"), ".kt", line));
          break;
        }
        case "scala": {
          // import a.b.C, a.b._, a.b.{C => D, E}: the path is one identifier per segment
          const base = n.childrenForFieldName("path").filter((c): c is Node => c !== null && c.isNamed).map((c) => c.text).join(".");
          if (!base) break;
          const selectors = n.namedChildren.find((c) => c?.type === "namespace_selectors");
          const wildcard = n.namedChildren.some((c) => c?.type === "namespace_wildcard");
          if (!selectors) {
            out.push(this.packagedImport(base, null, wildcard, ".scala", line));
            break;
          }
          for (const sel of selectors.namedChildren) {
            if (!sel) continue;
            if (sel.type === "arrow_renamed_identifier" || sel.type === "as_renamed_identifier") {
              const name = sel.childForFieldName("name")?.text;
              const alias = sel.childForFieldName("alias")?.text ?? null;
              if (name && alias !== "_") out.push(this.packagedImport(`${base}.${name}`, alias, false, ".scala", line));
            } else if (sel.type === "namespace_wildcard") out.push(this.packagedImport(base, null, true, ".scala", line));
            else out.push(this.packagedImport(`${base}.${sel.text}`, null, false, ".scala", line));
          }
          break;
        }
        case "swift": {
          // a Swift module is a SwiftPM target directory (Sources/<Module>); its declarations are all visible
          const module = n.namedChildren.find((c) => c?.type === "identifier")?.text.split(".")[0];
          if (!module) break;
          const files = this.dirSuffixMatch(`Sources/${module}`).flatMap((d) => this.filesIn(d, ".swift"));
          out.push({ line, specifier: module, files, ext: files.length === 0 ? module : null, bindings: [], star: true });
          break;
        }
        case "dart":
          out.push(this.dartImport(file, n, line));
          break;
        case "lua": {
          const imp = this.luaImport(file, n, line);
          if (imp) out.push(imp);
          break;
        }
        case "elixir": {
          // a module named in a remote call through an alias is already bound by the alias
          if (n.type === "alias" && out.some((o) => o.bindings.some(([l]) => l === n.text.split(".")[0]))) break;
          const imp = this.elixirImport(n, line);
          if (imp && !out.some((o) => o.specifier === imp.specifier && o.bindings.every(([l]) => imp.bindings.some(([k]) => k === l)))) out.push(imp);
          break;
        }
      }
    }
    return out;
  }

  private exists(file: string): boolean {
    return this.fileSet.has(file);
  }

  private firstExisting(candidates: readonly (string | null)[]): string[] {
    const hit = candidates.find((c): c is string => c !== null && this.exists(c));
    return hit ? [hit] : [];
  }

  /** Candidates for a path relative to the importing file's directory, with each extension. */
  private relative(file: string, spec: string, exts: readonly string[]): (string | null)[] {
    const dir = file.includes("/") ? file.slice(0, file.lastIndexOf("/")) : "";
    return exts.map((ext) => normalizePath(`${dir}/${spec}${ext}`));
  }

  private filesIn(dir: string, ext: string): readonly string[] {
    return this.layout.filesIn(dir, ext);
  }

  /** Project files whose path ends with the given relative path. */
  private suffixMatch(rel: string): string[] {
    return (this.filesByBase.get(rel.slice(rel.lastIndexOf("/") + 1)) ?? []).filter((f) => f === this.prefix + rel || f.endsWith(`/${rel}`)).sort();
  }

  /** Directories whose path ends with the given relative path. */
  private dirSuffixMatch(rel: string): string[] {
    return (this.dirsByBase.get(rel.slice(rel.lastIndexOf("/") + 1)) ?? []).filter((d) => d === this.prefix + rel || d.endsWith(`/${rel}`)).sort();
  }

  private pythonModule(file: string, dots: number, dotted: string): string[] {
    const path = dotted.split(".").filter((s) => s !== "").join("/");
    const bases: string[] = [];
    if (dots > 0) {
      let dir = file.includes("/") ? file.slice(0, file.lastIndexOf("/")) : "";
      for (let i = 1; i < dots; i++) dir = dir.includes("/") ? dir.slice(0, dir.lastIndexOf("/")) : "";
      bases.push(dir);
    } else {
      // the project root and src/ first, then the importing file's directories nearest first that are not regular
      // packages: a script's own directory is sys.path[0], and the parent of a top-level package is a source root
      bases.push(this.prefix.replace(/\/$/, ""), `${this.prefix}src`);
      for (let dir = file.slice(0, Math.max(0, file.lastIndexOf("/"))); dir.length >= this.prefix.length && dir !== ""; dir = dir.slice(0, Math.max(0, dir.lastIndexOf("/")))) {
        if (!bases.includes(dir) && !this.exists(`${dir}/__init__.py`)) bases.push(dir);
      }
    }
    for (const base of bases) {
      const stem = [base, path].filter((s) => s !== "").join("/");
      const hit = this.firstExisting(path === "" ? [`${stem}/__init__.py`] : [`${stem}.py`, `${stem}/__init__.py`, `${stem}.pyi`]);
      if (hit.length > 0) return hit;
    }
    return [];
  }

  private pythonImport(file: string, n: Node, line: number): Import[] {
    const out: Import[] = [];
    if (n.type === "import_statement") {
      for (const item of n.childrenForFieldName("name")) {
        if (!item) continue;
        const dotted = item.type === "aliased_import" ? item.childForFieldName("name")!.text : item.text;
        const alias = item.type === "aliased_import" ? item.childForFieldName("alias")!.text : dotted;
        const files = this.pythonModule(file, 0, dotted);
        const ext = files.length === 0 ? dotted : null;
        out.push({ line, specifier: dotted, files, ext, bindings: [[alias, { kind: "module", files, ext }]], star: false });
      }
      return out;
    }
    const moduleNode = n.childForFieldName("module_name");
    if (!moduleNode) return out;
    const rel = moduleNode.type === "relative_import";
    const dots = rel ? (moduleNode.descendantsOfType("import_prefix")[0]?.text.length ?? 1) : 0;
    const dotted = rel ? (moduleNode.descendantsOfType("dotted_name")[0]?.text ?? "") : moduleNode.text;
    const moduleFiles = this.pythonModule(file, dots, dotted);
    const ext = moduleFiles.length === 0 && !rel ? dotted : null;
    const bindings: [string, Binding][] = [];
    const files = new Set(moduleFiles);
    const star = n.namedChildren.some((c) => c?.type === "wildcard_import");
    for (const item of n.childrenForFieldName("name")) {
      if (!item) continue;
      const name = item.type === "aliased_import" ? item.childForFieldName("name")!.text : item.text;
      const alias = item.type === "aliased_import" ? item.childForFieldName("alias")!.text : name;
      const sub = this.pythonModule(file, dots, dotted === "" ? name : `${dotted}.${name}`);
      if (sub.length > 0) {
        for (const f of sub) files.add(f);
        bindings.push([alias, { kind: "module", files: sub, ext: null }]);
      } else {
        bindings.push([alias, { kind: "name", files: moduleFiles, name, ext }]);
      }
    }
    const specifier = `${".".repeat(dots)}${dotted}`;
    out.push({ line, specifier, files: [...files].sort(), ext, bindings, star });
    return out;
  }

  private goModule(dir: string): { dir: string; module: string } | null {
    if (this.goModules.has(dir)) return this.goModules.get(dir)!;
    let found: { dir: string; module: string } | null = null;
    const modFile = dir === "" ? "go.mod" : `${dir}/go.mod`;
    if (this.exists(modFile)) {
      const m = /^module\s+(\S+)/m.exec(readFileSync(this.absPath(modFile), "utf8"));
      if (m) found = { dir, module: m[1]! };
    }
    if (!found && dir !== "" && `${dir}/` !== this.prefix) found = this.goModule(dir.includes("/") ? dir.slice(0, dir.lastIndexOf("/")) : "");
    this.goModules.set(dir, found);
    return found;
  }

  private goImport(file: string, n: Node, line: number): Import {
    const path = stringContent(n.childForFieldName("path")) ?? "";
    const alias = n.childForFieldName("name")?.text;
    const dir = file.includes("/") ? file.slice(0, file.lastIndexOf("/")) : "";
    const mod = this.goModule(dir);
    let files: string[] = [];
    if (mod && (path === mod.module || path.startsWith(`${mod.module}/`))) {
      const rest = path.slice(mod.module.length).replace(/^\//, "");
      files = this.filesIn([mod.dir, rest].filter((s) => s !== "").join("/"), ".go").filter((f) => !f.endsWith("_test.go"));
    }
    const ext = files.length === 0 ? path : null;
    const local = alias && alias !== "_" && alias !== "." ? alias : path.slice(path.lastIndexOf("/") + 1);
    return { line, specifier: path, files, ext, bindings: [[local, { kind: "module", files, ext }]], star: alias === "." };
  }

  private javaImport(n: Node, line: number): Import {
    const isStatic = n.children.some((c) => c?.type === "static");
    const wildcard = n.children.some((c) => c?.type === "asterisk");
    const path = (n.namedChildren.find((c) => c !== null && (c.type === "scoped_identifier" || c.type === "identifier"))?.text ?? "").replace(/\s+/g, "");
    const segs = path.split(".");
    if (wildcard) {
      const dirs = this.dirSuffixMatch(segs.join("/"));
      const files = dirs.flatMap((d) => this.filesIn(d, ".java"));
      return { line, specifier: `${path}.*`, files, ext: files.length === 0 ? path : null, bindings: [], star: true };
    }
    const classSegs = isStatic ? segs.slice(0, -1) : segs;
    const className = classSegs[classSegs.length - 1] ?? path;
    const files = this.suffixMatch(`${classSegs.join("/")}.java`);
    const ext = files.length === 0 ? classSegs.slice(0, -1).join(".") || className : null;
    const binding: Binding = isStatic
      ? { kind: "name", files, name: `${className}.${segs[segs.length - 1]}`, ext }
      : { kind: "name", files, name: className, ext };
    return { line, specifier: path, files, ext, bindings: [[segs[segs.length - 1]!, binding]], star: false };
  }

  private rustCrateSrc(file: string): string {
    let dir = file.includes("/") ? file.slice(0, file.lastIndexOf("/")) : "";
    for (;;) {
      if (this.exists(dir === "" ? "Cargo.toml" : `${dir}/Cargo.toml`)) return dir === "" ? "src" : `${dir}/src`;
      if (dir === "" || `${dir}/` === this.prefix) return `${this.prefix}src`;
      dir = dir.includes("/") ? dir.slice(0, dir.lastIndexOf("/")) : "";
    }
  }

  private rustModuleFile(dir: string, segs: readonly string[]): string[] {
    const stem = [dir, ...segs].filter((s) => s !== "").join("/");
    return this.firstExisting([`${stem}.rs`, `${stem}/mod.rs`]);
  }

  private rustImport(file: string, n: Node, line: number): Import[] {
    const dir = file.includes("/") ? file.slice(0, file.lastIndexOf("/")) : "";
    const base = /(^|\/)(mod|lib|main)\.rs$/.test(file) ? dir : file.slice(0, -3);
    if (n.type === "mod_item") {
      if (n.childForFieldName("body")) return [];
      const name = n.childForFieldName("name")!.text;
      const files = this.rustModuleFile(base, [name]);
      return [{ line, specifier: `mod ${name}`, files, ext: null, bindings: [[name, { kind: "module", files, ext: null }]], star: false }];
    }
    const paths: { segs: string[]; alias: string | null; star: boolean }[] = [];
    const walk = (node: Node, prefix: string[]): void => {
      switch (node.type) {
        case "scoped_use_list": {
          const p = node.childForFieldName("path");
          const list = node.childForFieldName("list");
          const next = p ? [...prefix, ...p.text.split("::")] : prefix;
          if (list) for (const c of list.namedChildren) if (c) walk(c, next);
          break;
        }
        case "use_list":
          for (const c of node.namedChildren) if (c) walk(c, prefix);
          break;
        case "use_as_clause":
          paths.push({ segs: [...prefix, ...node.childForFieldName("path")!.text.split("::")], alias: node.childForFieldName("alias")!.text, star: false });
          break;
        case "use_wildcard":
          paths.push({ segs: [...prefix, ...node.text.replace(/::\*$/, "").split("::")].filter((s) => s !== "*"), alias: null, star: true });
          break;
        default:
          paths.push({ segs: [...prefix, ...node.text.split("::")], alias: null, star: false });
      }
    };
    const arg = n.childForFieldName("argument");
    if (arg) walk(arg, []);
    return paths.map(({ segs, alias, star }) => {
      const specifier = segs.join("::");
      let root: string | null = null;
      let rest = segs;
      if (segs[0] === "crate") {
        root = this.rustCrateSrc(file);
        rest = segs.slice(1);
      } else if (segs[0] === "self") {
        root = base;
        rest = segs.slice(1);
      } else if (segs[0] === "super") {
        root = /(^|\/)(mod|lib|main)\.rs$/.test(file) ? (dir.includes("/") ? dir.slice(0, dir.lastIndexOf("/")) : "") : dir;
        rest = segs.slice(1);
      } else if (this.rustModuleFile(base, [segs[0]!]).length > 0) {
        root = base;
      }
      const local = alias ?? segs[segs.length - 1]!;
      if (root === null) {
        const ext = segs.slice(0, star ? segs.length : -1).join("::") || segs[0]!;
        return { line, specifier, files: [], ext, bindings: star ? [] : [[local, { kind: "name", files: [], name: segs[segs.length - 1]!, ext }] as [string, Binding]], star };
      }
      for (let k = rest.length; k >= 1; k--) {
        const files = this.rustModuleFile(root, rest.slice(0, k));
        if (files.length === 0) continue;
        if (k === rest.length) {
          return { line, specifier, files, ext: null, bindings: star ? [] : [[local, { kind: "module", files, ext: null }] as [string, Binding]], star };
        }
        return { line, specifier, files, ext: null, bindings: [[local, { kind: "name", files, name: rest.slice(k).join("."), ext: null }] as [string, Binding]], star: false };
      }
      // an item of the crate root module
      const rootFile = this.firstExisting([`${root}/lib.rs`, `${root}/main.rs`, `${root}/mod.rs`]);
      return { line, specifier, files: rootFile, ext: null, bindings: [[local, { kind: "name", files: rootFile, name: rest.join("."), ext: null }] as [string, Binding]], star };
    });
  }

  private phpImport(file: string, n: Node, line: number): Import[] {
    if (n.type !== "namespace_use_declaration") {
      const spec = stringContent(n);
      if (spec === null) return [];
      const files = this.firstExisting([...this.relative(file, spec.replace(/^\//, ""), [""]), `${this.prefix}${spec.replace(/^\//, "")}`]);
      return [{ line, specifier: spec, files, ext: null, bindings: [], star: true }];
    }
    const out: Import[] = [];
    for (const clause of n.descendantsOfType("namespace_use_clause")) {
      if (!clause) continue;
      const nameNode = clause.namedChildren.find((c) => c !== null && (c.type === "qualified_name" || c.type === "name"));
      if (!nameNode) continue;
      const path = nameNode.text.replace(/^\\/, "");
      const segs = path.split("\\");
      const alias = clause.childForFieldName("alias")?.text ?? segs[segs.length - 1]!;
      let files: string[] = [];
      for (let k = 0; k < segs.length && files.length === 0; k++) {
        const rest = segs.slice(k);
        if (rest.length < 2 && segs.length >= 2 && k < segs.length - 1) continue;
        files = this.suffixMatch(`${rest.join("/")}.php`);
      }
      const ext = files.length === 0 ? segs.slice(0, -1).join("\\") || path : null;
      out.push({ line, specifier: path, files, ext, bindings: [[alias, { kind: "name", files, name: segs[segs.length - 1]!, ext }]], star: false });
    }
    return out;
  }

  /**
   * A Kotlin or Scala import of a.b.C (or a.b.* with star): the file a/b/C.<ext> when one exists (a class per
   * file), else the files of the package directory a/b, among which the name is looked up.
   */
  private packagedImport(path: string, alias: string | null, star: boolean, ext: string, line: number): Import {
    const segs = path.split(".");
    if (star) {
      const files = this.dirSuffixMatch(segs.join("/")).flatMap((d) => this.filesIn(d, ext));
      return { line, specifier: `${path}.*`, files, ext: files.length === 0 ? path : null, bindings: [], star: true };
    }
    const name = segs[segs.length - 1]!;
    const pkg = segs.slice(0, -1);
    const own = this.suffixMatch(`${segs.join("/")}${ext}`);
    const files = own.length > 0 ? own : pkg.length > 0 ? this.dirSuffixMatch(pkg.join("/")).flatMap((d) => this.filesIn(d, ext)) : [];
    const external = files.length === 0 ? pkg.join(".") || name : null;
    return { line, specifier: path, files, ext: external, bindings: [[alias ?? name, { kind: "name", files, name, ext: external }]], star: false };
  }

  /** A Dart import: relative or package: URI (package:<name>/<path> is lib/<path>), dart: libraries are external. */
  private dartImport(file: string, n: Node, line: number): Import {
    const uri = stringContent(n.namedChildren.find((c) => c?.type === "configurable_uri")) ?? "";
    const prefix = n.namedChildren.find((c) => c?.type === "identifier")?.text ?? null;
    const shown = n.namedChildren.filter((c): c is Node => c?.type === "combinator" && c.text.startsWith("show")).flatMap((c) => c.namedChildren.filter((x): x is Node => x?.type === "identifier").map((x) => x.text));
    const pkg = /^package:[^/]+\/(.+)$/.exec(uri);
    const files = uri.startsWith("dart:") ? [] : pkg ? this.suffixMatch(`lib/${pkg[1]}`) : this.firstExisting(this.relative(file, uri, [""]));
    const ext = files.length === 0 ? uri : null;
    const bindings: [string, Binding][] = prefix
      ? [[prefix, { kind: "module", files, ext }]]
      : shown.map((name) => [name, { kind: "name", files, name, ext }] as [string, Binding]);
    return { line, specifier: uri, files, ext, bindings, star: prefix === null && shown.length === 0 };
  }

  /**
   * A Lua require("a.b") with a literal name: a/b.lua or a/b/init.lua under the importing file's directory or one
   * of its ancestors (package.path's "./?.lua" from wherever the program starts). local m = require("a.b") binds m
   * to the module; a bare require only records the import.
   */
  private luaImport(file: string, n: Node, line: number): Import | null {
    const name = stringContent(n.childForFieldName("arguments")?.namedChildren.find((c) => c?.type === "string"));
    if (!name) return null;
    const path = name.split(".").join("/");
    let files: string[] = [];
    for (let dir = file.includes("/") ? file.slice(0, file.lastIndexOf("/")) : ""; ; dir = dir.includes("/") ? dir.slice(0, dir.lastIndexOf("/")) : "") {
      const stem = dir === "" ? path : `${dir}/${path}`;
      files = this.firstExisting([`${stem}.lua`, `${stem}/init.lua`]);
      if (files.length > 0 || dir === "" || dir.length < this.prefix.length) break;
    }
    const ext = files.length === 0 ? name : null;
    // local m = require("x"): the first name of the declaration the call initializes
    const assign = n.parent?.parent?.type === "assignment_statement" && n.parent.type === "expression_list" ? n.parent.parent : null;
    const local = assign?.namedChildren.find((c) => c?.type === "variable_list")?.childForFieldName("name");
    const bindings: [string, Binding][] = local?.type === "identifier" ? [[local.text, { kind: "module", files, ext }]] : [];
    return { line, specifier: name, files, ext, bindings, star: false };
  }

  /** Project files of an Elixir module by the Mix convention: Shop.OrderService lives in .../shop/order_service.ex. */
  private elixirModule(name: string): string[] {
    const path = name
      .split(".")
      .map((s) => s.replace(/([A-Z]+)([A-Z][a-z])/g, "$1_$2").replace(/([a-z\d])([A-Z])/g, "$1_$2").toLowerCase())
      .join("/");
    return this.suffixMatch(`lib/${path}.ex`);
  }

  /**
   * An Elixir alias, import, require or use, or a module named in a remote call (Shop.Store.save(x) needs no
   * alias). A module binds as a name so calls resolve to the members of its defmodule.
   */
  private elixirImport(n: Node, line: number): Import | null {
    const module = (name: string, local: string): Import => {
      const erlang = name.startsWith(":");
      const files = erlang ? [] : this.elixirModule(name);
      if (files.length === 0) {
        const ext = name.replace(/^:/, "");
        return { line, specifier: name, files, ext, bindings: [[local, { kind: "module", files, ext }]], star: false };
      }
      return { line, specifier: name, files, ext: null, bindings: [[local, { kind: "name", files, name, ext: null }]], star: false };
    };
    if (n.type !== "call") return n.type === "alias" || n.type === "atom" ? module(n.text, n.text) : null;
    const kw = n.childForFieldName("target")?.text;
    const args = n.namedChildren.find((c) => c?.type === "arguments");
    const first = args?.namedChildren[0];
    if (!first) return null;
    if (first.type === "dot" && first.childForFieldName("right")?.type === "tuple") {
      // alias A.{B, C}: one import per module, merged into one record with every binding
      const base = first.childForFieldName("left")?.text ?? "";
      const parts = (first.childForFieldName("right")?.namedChildren ?? []).filter((c): c is Node => c?.type === "alias").map((c) => module(`${base}.${c.text}`, c.text.split(".").at(-1)!));
      return parts.length === 0 ? null : { line, specifier: `${base}.{${parts.map((p) => p.bindings[0]![0]).join(", ")}}`, files: parts.flatMap((p) => p.files), ext: parts.every((p) => p.ext !== null) ? base : null, bindings: parts.flatMap((p) => p.bindings), star: false };
    }
    if (first.type !== "alias" && first.type !== "atom") return null;
    const as = args?.namedChildren.find((c) => c?.type === "keywords")?.namedChildren.find((p) => p?.childForFieldName("key")?.text.replace(/[:\s]+$/, "") === "as")?.childForFieldName("value")?.text;
    const imp = module(first.text, as ?? (kw === "alias" ? first.text.split(".").at(-1)! : first.text));
    // import makes the module's functions callable unqualified
    return kw === "import" ? { ...imp, star: true } : imp;
  }

  private namespaceImport(ns: string, ext: string, line: number): Import {
    const alias = /^(\w+)\s*=\s*(.+)$/.exec(ns);
    const path = (alias ? alias[2]! : ns).trim();
    const dirs = this.dirSuffixMatch(path.split(".").join("/"));
    const files = dirs.flatMap((d) => this.filesIn(d, ext));
    const external = files.length === 0 ? path : null;
    const bindings: [string, Binding][] = alias ? [[alias[1]!, { kind: "module", files, ext: external }]] : [];
    return { line, specifier: path, files, ext: external, bindings, star: !alias };
  }

  // ------------------------------------------------------------------ references

  /** A Java or Go field named name of a class or its ancestors, with the level it was found at. */
  private fieldIn(ref: ClassRef, name: string): { id: string; level: number } | null {
    for (const c of this.lineage(ref, 0)) {
      if (!this.exists(c.ref.file)) continue;
      const f = this.file(c.ref.file).fields.find((x) => x.owner === c.ref.def.qualified && x.name === name);
      if (f) return { id: symbolId(c.ref.file, f.qualified), level: c.level };
    }
    return null;
  }

  /** The one project definition named name in files, or null when none or several match. */
  private single(p: ParsedFile, files: readonly string[], name: string): string | null {
    return this.only(this.topLevel(p, files, name, -1));
  }

  private only(hits: readonly ClassRef[]): string | null {
    return hits.length === 1 ? symbolId(hits[0]!.file, hits[0]!.def.qualified) : null;
  }

  /** What a bare name refers to: a field through implicit this, an imported or same-file or same-package definition. */
  private nameTarget(p: ParsedFile, name: string, pos: number): { id: string; confidence: number } | null {
    if (this.localAt(p, name, pos)) return null;
    if (IMPLICIT_THIS.has(p.lang)) {
      const encl = this.enclosing(p, pos);
      const owner = encl && (encl.kind === "method" || encl.kind === "class") ? this.ownerAt(p, pos) : null;
      const f = owner ? this.fieldIn(owner, name) : null;
      if (f) return { id: f.id, confidence: f.level === 0 ? TYPED_CONFIDENCE : HIERARCHY_CONFIDENCE };
    }
    const binding = p.bindings.get(name);
    if (binding?.kind === "name") {
      const id = this.single(p, binding.files, binding.name);
      return id ? { id, confidence: TYPED_CONFIDENCE } : null;
    }
    if (binding) return null;
    const id = this.single(p, [p.file], name) ?? this.only(this.pick(p, this.inPackage(p, "qualified", name), -1));
    return id ? { id, confidence: TYPED_CONFIDENCE } : null;
  }

  /** What obj.name refers to: a field or method of obj's class, or a definition of obj's module. */
  private memberTarget(p: ParsedFile, recv: Expr, name: string): { id: string; confidence: number } | null {
    const v = this.typeOf(p, recv, 0);
    if (v?.k === "module") {
      const id = this.single(p, v.files, name);
      return id ? { id, confidence: TYPED_CONFIDENCE } : null;
    }
    if (v?.k !== "class") return null;
    const f = this.fieldIn(v.ref, name);
    if (f) return { id: f.id, confidence: Math.min(v.conf, f.level === 0 ? TYPED_CONFIDENCE : HIERARCHY_CONFIDENCE) };
    const m = this.members(v.ref, name, -1, 0);
    if (m.hits.length !== 1) return null;
    const level = m.dispatch ? DISPATCH_CONFIDENCE : m.level === 0 ? TYPED_CONFIDENCE : HIERARCHY_CONFIDENCE;
    return { id: symbolId(m.hits[0]!.file, m.hits[0]!.def.qualified), confidence: Math.min(v.conf, level) };
  }

  /**
   * Reference facts of a file: resolved calls at their called name, and names, member accesses, type names and
   * imported names that resolve to a project symbol. Locals and parameters are not symbols and yield nothing.
   */
  private refs(p: ParsedFile, resolutions: readonly Resolution[]): RefFact[] {
    const file = p.file;
    const out = new Map<string, RefFact>();
    const owner = (pos: number) => {
      const d = this.enclosing(p, pos);
      return d ? symbolId(file, d.qualified) : moduleId(file);
    };
    const add = (pos: number, toId: string, kind: RefKind, range: Range, confidence: number, detail: string) => {
      const key = `${range.startLine}:${range.startCol}:${toId}`;
      if (out.has(key)) return;
      out.set(key, { fromId: owner(pos), toId, kind, range, provenance: { source: "scope", file, startLine: range.startLine, endLine: range.endLine, confidence, detail } });
    };
    p.calls.forEach((call, i) => {
      const r = resolutions[i]!;
      const range = { startLine: call.nameLine + 1, startCol: call.nameCol + 1, endLine: call.nameLine + 1, endCol: call.nameCol + 1 + call.callee.length };
      for (const t of r.targets) if (!t.id.startsWith("ext:")) add(call.pos, t.id, "call", range, r.confidence, r.detail);
      // getattr(self, name) with a computed name may reach any member of the class
      if (p.lang === "python" && call.receiver === null && DYNAMIC_ATTR.has(call.callee) && SPECS.python.selfNames.includes(call.args[0]?.text ?? "") && call.args[1]?.str === null) {
        const owner = this.ownerAt(p, call.pos);
        if (owner?.file === file) add(call.pos, symbolId(file, owner.def.qualified), "read", range, TYPED_CONFIDENCE, DYNAMIC_MEMBER_ACCESS);
      }
    });
    for (const o of p.occurrences) {
      let hit: { id: string; confidence: number } | null = null;
      let kind: RefKind;
      switch (o.k) {
        case "name":
          hit = this.nameTarget(p, o.name, o.pos);
          kind = o.write ? "write" : "read";
          break;
        case "member":
          hit = this.memberTarget(p, o.recv, o.name);
          kind = o.write ? "write" : "read";
          break;
        case "type": {
          const v = this.resolveType(p, o.type, o.pos, 0);
          hit = v?.k === "class" ? { id: symbolId(v.ref.file, v.ref.def.qualified), confidence: TYPED_CONFIDENCE } : null;
          kind = "type";
          break;
        }
        case "import": {
          const b = p.bindings.get(o.local);
          const id = b?.kind === "name" ? this.single(p, b.files, b.name) : null;
          hit = id ? { id, confidence: IMPORT_CONFIDENCE } : null;
          kind = "import";
          break;
        }
      }
      if (hit) add(o.pos, hit.id, kind, o.range, hit.confidence, o.k);
    }
    return sortBy([...out.values()], (r) => [r.range.startLine, r.range.startCol, r.toId]);
  }

  // ------------------------------------------------------------------ scope resolution

  private packageSiblings(p: { file: string; lang: SyntaxLanguage }): readonly string[] {
    return this.layout.siblings(p.file, p.lang);
  }

  /** The definitions index of the package of a file (null for languages without packages). */
  private packageIndex(p: { file: string; lang: SyntaxLanguage }): PackageIndex | null {
    const ext = PACKAGE_EXT[p.lang];
    if (ext === undefined) return null;
    const dir = dirOf(p.file);
    const key = `${dir}\0${ext}`;
    let idx = this.packages.get(key);
    if (idx) return idx;
    idx = { classes: new Map(), qualified: new Map(), methods: new Map(), byOwner: new Map(), globals: new Map() };
    const add = <T>(m: Map<string, T[]>, k: string, v: T) => {
      const list = m.get(k);
      if (list) list.push(v);
      else m.set(k, [v]);
    };
    for (const f of this.layout.packageFiles(p.lang, dir, ext)) {
      const q = this.file(f);
      for (const def of q.defs) {
        const ref = { file: f, def };
        if (def.kind === "class") add(idx.classes, def.name, ref);
        if (def.kind === "method") add(idx.methods, def.name, ref);
        if (def.kind === "method" && def.owner !== null) add(idx.byOwner, def.owner, ref);
        // a repeated name is qualified name@line: it answers lookups of name (see topLevel)
        add(idx.qualified, def.qualified.split("@")[0]!, ref);
      }
      for (const [name, locals] of q.localsByName) if (locals.some((l) => l.global)) add(idx.globals, name, f);
    }
    this.packages.set(key, idx);
    return idx;
  }

  /** Definitions of a file's package siblings (not the file itself) under a key of one of the package maps. */
  private inPackage(p: { file: string; lang: SyntaxLanguage }, map: "classes" | "qualified" | "methods" | "byOwner", key: string): ClassRef[] {
    const list = this.packageIndex(p)?.[map].get(key);
    return list ? list.filter((r) => isSibling(p, r.file)) : [];
  }

  /** Methods of a class declared in its own file, then in the other files of its package (Go). */
  private packageMethods(ref: ClassRef, lang: SyntaxLanguage): ClassRef[] {
    const own = this.defsOf(ref.file).filter((d) => d.kind === "method" && d.owner === ref.def.qualified).map((def) => ({ file: ref.file, def }));
    return [...own, ...this.inPackage({ file: ref.file, lang }, "byOwner", ref.def.qualified)];
  }

  private defsOf(file: string): Def[] {
    return this.exists(file) && SPECS[languageOf(file) as SyntaxLanguage] !== undefined ? this.file(file).defs : [];
  }

  private find(files: readonly string[], match: (d: Def) => boolean): ClassRef[] {
    const out: ClassRef[] = [];
    for (const f of files) for (const d of this.defsOf(f)) if (match(d)) out.push({ file: f, def: d });
    return out;
  }

  private starFiles(p: ParsedFile): string[] {
    return [...new Set(p.imports.filter((i) => i.star || i.bindings.length === 0).flatMap((i) => i.files))].sort();
  }

  /** The binding visible at pos with the latest declaration, or undefined. */
  private localAt(p: ParsedFile, name: string, pos: number): Local | undefined {
    let best: Local | undefined;
    for (const l of p.localsByName.get(name) ?? []) {
      if (l.start <= pos && pos < l.end && (!best || l.start > best.start || (l.start === best.start && l.pos > best.pos))) best = l;
    }
    return best;
  }

  private enclosing(p: ParsedFile, pos: number): Def | null {
    let best: Def | null = null;
    for (const d of p.defs) if (d.start <= pos && pos < d.end && (best === null || d.end - d.start <= best.end - best.start)) best = d;
    return best;
  }

  /** The class whose member the code at pos is (self, this, implicit this). */
  private ownerAt(p: ParsedFile, pos: number): ClassRef | null {
    const d = this.enclosing(p, pos);
    const owner = !d ? null : d.kind === "class" ? d.qualified : d.owner;
    if (owner === null) return null;
    const own = p.defs.find((x) => x.kind === "class" && x.qualified === owner);
    if (own) return { file: p.file, def: own };
    // a Go method on a type declared in another file of the package, a Rust impl of a type declared elsewhere
    const found = this.findClass(p, owner.slice(owner.lastIndexOf(".") + 1), pos);
    if (found.refs.length === 1) return found.refs[0]!;
    return { file: p.file, def: { ...d!, qualified: owner, kind: "class", cls: null } };
  }

  /** Project classes named name visible at pos: same file, imported name, package, then wildcard imports. */
  private findClass(p: ParsedFile, name: string, pos: number): { refs: ClassRef[]; ext: string | null } {
    const isClass = (d: Def) => d.kind === "class" && d.name === name;
    const same = this.find([p.file], isClass);
    if (same.length > 0) return { refs: same, ext: null };
    const binding = p.bindings.get(name);
    if (binding?.kind === "name") {
      const hit = this.find(binding.files, (d) => d.kind === "class" && (d.qualified === binding.name || d.name === binding.name));
      return { refs: hit, ext: hit.length === 0 ? binding.ext : null };
    }
    const siblings = this.inPackage(p, "classes", name);
    if (siblings.length > 0) return { refs: siblings, ext: null };
    void pos;
    const star = this.find(this.starFiles(p), isClass);
    return { refs: star, ext: star.length === 0 && p.lang === "java" && JAVA_LANG.has(name) ? "java.lang" : null };
  }

  private resolveType(p: ParsedFile, t: TypeRef, pos: number, depth: number): Val | null {
    if (depth > MAX_INFER_DEPTH) return null;
    if (/^(Self|self|static)$/.test(t.name)) {
      const o = this.ownerAt(p, pos);
      return o ? { k: "class", ref: o, static: false, conf: 1 } : null;
    }
    if (t.qualifier !== null) {
      const qe = dottedExpr(t.qualifier, pos, []);
      const q = qe ? this.typeOf(p, qe, depth + 1) : null;
      if (q?.k === "module") {
        const hit = this.find(q.files, (d) => d.kind === "class" && d.name === t.name);
        if (hit.length === 1) return { k: "class", ref: hit[0]!, static: false, conf: 1 };
        if (hit.length === 0 && q.ext !== null) return { k: "ext", module: q.ext, type: t.name, value: true, conf: 1 };
        return null;
      }
      if (q?.k === "class") {
        const nested = this.find([q.ref.file], (d) => d.kind === "class" && d.qualified === `${q.ref.def.qualified}.${t.name}`);
        return nested.length === 1 ? { k: "class", ref: nested[0]!, static: false, conf: 1 } : null;
      }
      if (q?.k === "ext") return { k: "ext", module: q.module, type: t.name, value: true, conf: 1 };
      const fq = q === null ? this.javaQualified(p, t.qualifier, t.name, pos) : null;
      if (fq) return { ...fq, ...(fq.k === "class" ? { static: false } : { value: true }) } as Val;
      // a namespace or package path that is no binding (C# namespaces): the name decides
    }
    const found = this.findClass(p, t.name, pos);
    if (found.refs.length === 1) return { k: "class", ref: found.refs[0]!, static: false, conf: 1 };
    if (found.refs.length === 0 && found.ext !== null) return { k: "ext", module: found.ext, type: t.name, value: true, conf: 1 };
    return null;
  }

  /**
   * A Java class named by its fully qualified name (java.io.File, org.acme.util.Helper): the project class at the
   * package path, or an external type of that package. Null when the qualifier is no package path or a variable.
   */
  private javaQualified(p: ParsedFile, qualifier: string, name: string, pos: number): Val | null {
    if (p.lang !== "java" || !JAVA_PACKAGE.test(qualifier) || !/^[A-Z]/.test(name)) return null;
    const root = qualifier.split(".")[0]!;
    if (this.localAt(p, root, pos) || p.bindings.has(root)) return null;
    const files = this.suffixMatch(`${qualifier.replace(/\./g, "/")}/${name}.java`);
    const cls = this.find(files, (d) => d.kind === "class" && d.qualified === name);
    if (cls.length === 1) return { k: "class", ref: cls[0]!, static: true, conf: 1 };
    return files.length === 0 ? { k: "ext", module: qualifier, type: name, value: false, conf: 1 } : null;
  }

  /** Module-level variables named name in files, typed in their own file. */
  private globalVal(files: readonly string[], name: string, depth: number): Val | null {
    for (const f of files) {
      if (!this.exists(f) || SPECS[languageOf(f) as SyntaxLanguage] === undefined) continue;
      const q = this.file(f);
      const g = (q.localsByName.get(name) ?? []).find((l) => l.global);
      if (g) return this.localVal(q, g, depth + 1);
    }
    return null;
  }

  private localVal(p: ParsedFile, l: Local, depth: number): Val | null {
    if (l.type) {
      const t = this.resolveType(p, l.type, l.pos, depth + 1);
      if (t) return t;
    }
    return l.init ? this.typeOf(p, l.init, depth + 1) : null;
  }

  /** Value of a field of a class or its ancestors, typed in the declaring file. */
  private fieldVal(ref: ClassRef, name: string, depth: number): Val | null {
    for (const c of this.lineage(ref, depth)) {
      const slots = c.ref.def.cls?.fields.get(name) ?? [];
      const q = this.file(c.ref.file);
      for (const slot of slots) {
        const v = slot.type ? this.resolveType(q, slot.type, c.ref.def.start, depth + 1) : slot.init ? this.typeOf(q, slot.init, depth + 1) : null;
        if (v) return v;
      }
    }
    return null;
  }

  /** The class and its ancestors, breadth first, with their distance; external bases as modules. */
  private lineage(ref: ClassRef, depth: number): { ref: ClassRef; level: number }[] {
    const out: { ref: ClassRef; level: number }[] = [];
    const seen = new Set<string>();
    let frontier = [ref];
    for (let level = 0; frontier.length > 0 && level <= MAX_INFER_DEPTH; level++) {
      const next: ClassRef[] = [];
      for (const r of frontier) {
        const key = symbolId(r.file, r.def.qualified);
        if (seen.has(key)) continue;
        seen.add(key);
        out.push({ ref: r, level });
        for (const b of this.bases(r, depth)) if (b.k === "class") next.push(b.ref);
      }
      frontier = next;
    }
    return out;
  }

  private bases(ref: ClassRef, depth: number): Val[] {
    if (depth > MAX_INFER_DEPTH || !this.exists(ref.file)) return [];
    const q = this.file(ref.file);
    const refs = [...(ref.def.cls?.bases ?? [])];
    // Rust: traits implemented for the type in its file
    for (const impl of q.scopes.traitImpls) if (impl.type === ref.def.name) refs.push(impl.trait);
    return refs.map((t) => this.resolveType(q, t, ref.def.start, depth + 1)).filter((v): v is Val => v !== null);
  }

  /** Methods named name of a class or its nearest ancestor that has one. */
  private members(ref: ClassRef, name: string, args: number, depth: number): { hits: ClassRef[]; level: number; dispatch: boolean; ext: string | null } {
    for (const c of this.lineage(ref, depth)) {
      // Go methods may be declared in any file of the type's package
      let hits =
        languageOf(c.ref.file) === "go"
          ? this.packageMethods(c.ref, "go").filter((h) => h.def.name === name)
          : this.find([c.ref.file], (d) => d.kind === "method" && d.owner === c.ref.def.qualified && d.name === name);
      if (hits.length === 0) continue;
      const exact = hits.filter((h) => h.def.params === args);
      if (exact.length > 0) hits = exact;
      const dispatch = (c.ref.def.cls?.iface ?? false) || hits.some((h) => h.def.abstract);
      return { hits, level: c.level, dispatch, ext: null };
    }
    const ext = this.lineage(ref, depth)
      .flatMap((c) => this.bases(c.ref, depth))
      .find((b): b is Extract<Val, { k: "ext" }> => b.k === "ext");
    return { hits: [], level: 0, dispatch: false, ext: ext?.module ?? null };
  }

  private typeOf(p: ParsedFile, e: Expr, depth: number): Val | null {
    if (depth > MAX_INFER_DEPTH) return null;
    const dotted = dottedText(e);
    if (dotted !== null && e.k === "field") {
      const b = p.bindings.get(dotted);
      if (b?.kind === "module") return { k: "module", files: b.files, ext: b.ext };
      const fq = this.javaQualified(p, dotted.slice(0, dotted.lastIndexOf(".")), e.name, e.pos);
      if (fq) return fq;
    }
    switch (e.k) {
      case "self": {
        const o = this.ownerAt(p, e.pos);
        return o ? { k: "class", ref: o, static: false, conf: 1 } : null;
      }
      case "super":
        return null;
      case "name": {
        const l = this.localAt(p, e.name, e.pos);
        if (l) return this.localVal(p, l, depth);
        if (IMPLICIT_THIS.has(p.lang)) {
          const o = this.enclosing(p, e.pos)?.kind === "method" ? this.ownerAt(p, e.pos) : null;
          const f = o ? this.fieldVal(o, e.name, depth + 1) : null;
          if (f) return f;
        }
        const b = p.bindings.get(e.name);
        if (b?.kind === "module") return { k: "module", files: b.files, ext: b.ext };
        if (b?.kind === "name") {
          const cls = this.find(b.files, (d) => d.kind === "class" && (d.qualified === b.name || d.name === b.name));
          if (cls.length === 1) return { k: "class", ref: cls[0]!, static: true, conf: 1 };
          const g = this.globalVal(b.files, b.name, depth);
          if (g) return g;
          return b.ext !== null ? { k: "ext", module: b.ext, type: b.name, value: false, conf: 1 } : null;
        }
        const found = this.findClass(p, e.name, e.pos);
        if (found.refs.length === 1) return { k: "class", ref: found.refs[0]!, static: true, conf: 1 };
        if (found.refs.length === 0 && found.ext !== null) return { k: "ext", module: found.ext, type: e.name, value: false, conf: 1 };
        const globals = this.packageIndex(p)?.globals.get(e.name) ?? [];
        return this.globalVal(globals.filter((f) => isSibling(p, f)), e.name, depth);
      }
      case "field": {
        const of = this.typeOf(p, e.of, depth + 1);
        if (!of) return null;
        if (of.k === "module") {
          const cls = this.find(of.files, (d) => d.kind === "class" && d.qualified === e.name);
          if (cls.length === 1) return { k: "class", ref: cls[0]!, static: true, conf: 1 };
          const g = this.globalVal(of.files, e.name, depth);
          if (g) return g;
          return of.ext !== null ? { k: "ext", module: of.ext, type: e.name, value: false, conf: 1 } : null;
        }
        if (of.k === "class") {
          const f = this.fieldVal(of.ref, e.name, depth + 1);
          return f ? lowered(f, of.conf) : null;
        }
        // a member of an external value has an unknown type in the same module; a member of a module path stays a path
        return of.value || of.type === null ? { ...of, type: null, value: true } : { ...of, type: `${of.type}.${e.name}` };
      }
      case "new":
      case "typed":
        return this.resolveType(p, e.type, e.pos, depth + 1);
      case "call": {
        const recv = e.recv ? this.typeOf(p, e.recv, depth + 1) : null;
        // the result of an external call: a value of that module whose type skim does not know
        if (recv?.k === "ext") return { ...recv, type: null, value: true };
        if (recv?.k === "module" && recv.ext !== null && recv.files.length === 0) return { k: "ext", module: recv.ext, type: null, value: true, conf: 1 };
        const r = this.resolve(p, { recv: e.recv, opaque: false, name: e.name, pos: e.pos, args: e.args, isNew: false }, depth + 1);
        if (r.ambiguous) return null;
        if (r.hits.length === 0) {
          if (recv?.k === "class" && recv.static && e.name === "new") return { k: "class", ref: recv.ref, static: false, conf: recv.conf };
          if (r.module !== null) return { k: "ext", module: r.module, type: null, value: true, conf: 1 };
          return null;
        }
        const results = r.hits.map((h) => this.resultOf(h, depth + 1));
        const first = results[0];
        if (!first || results.some((v) => v === null || !sameVal(v, first))) return null;
        return lowered(first, r.confidence);
      }
    }
  }

  /** What calling a definition yields: an instance of a class, else the declared or inferred return type. */
  private resultOf(h: ClassRef, depth: number): Val | null {
    if (h.def.kind === "class") return { k: "class", ref: h, static: false, conf: 1 };
    const q = this.file(h.file);
    if (h.def.returns) return this.resolveType(q, h.def.returns, h.def.start + 1, depth + 1);
    const vals = h.def.returnExprs.map((x) => this.typeOf(q, x, depth + 1));
    const first = vals[0];
    return first && vals.every((v) => v !== null && sameVal(v, first)) ? first : null;
  }

  private targetsOf(hits: readonly ClassRef[]): Target[] {
    return sortBy(
      hits.map((h) => ({ id: symbolId(h.file, h.def.qualified), kind: h.def.kind })),
      (t) => [t.id],
    );
  }

  private found(hits: ClassRef[], confidence: number, detail: string): Resolution {
    return { targets: this.targetsOf(hits), hits, confidence, detail, module: null, ambiguous: false };
  }

  private ext(module: string, name: string, confidence: number, detail: string): Resolution {
    return { targets: [{ id: `ext:${module}#${name}`, kind: "function" }], hits: [], confidence, detail, module, ambiguous: false };
  }

  private viaMembers(ref: ClassRef, site: Site, conf: number, skipOwn: boolean, depth: number): Resolution {
    const start = skipOwn ? this.bases(ref, depth).filter((b): b is Extract<Val, { k: "class" }> => b.k === "class") : [{ ref }];
    for (const s of start) {
      const m = this.members(s.ref, site.name, site.args, depth + 1);
      if (m.hits.length === 0) {
        if (m.ext !== null) return { ...NONE, module: m.ext };
        continue;
      }
      const level = m.dispatch ? DISPATCH_CONFIDENCE : m.level === 0 && !skipOwn ? TYPED_CONFIDENCE : HIERARCHY_CONFIDENCE;
      const how = m.dispatch ? "dispatch" : m.level === 0 && !skipOwn ? "declared type" : "inherited";
      return this.found(m.hits, Math.min(level, conf), `${how} ${s.ref.def.qualified}`);
    }
    return NONE;
  }

  /** A receiver of unknown type: the method only when exactly one visible file declares one of that name. */
  private byName(p: ParsedFile, site: Site): Resolution {
    const pkg = this.packageIndex(p) === null ? [] : [p.file, ...this.packageSiblings(p)];
    const inPkg = new Set(pkg);
    const others = [...new Set([...(pkg.length === 0 ? [p.file] : []), ...p.imports.flatMap((i) => i.files)])].filter((f) => !inPkg.has(f));
    const fromPkg = pkg.length === 0 ? [] : [...this.find([p.file], (d) => d.kind === "method" && d.name === site.name), ...this.inPackage(p, "methods", site.name)];
    // in file order, like a scan of the sorted visible files
    const hits = sortBy([...fromPkg, ...this.find(others, (d) => d.kind === "method" && d.name === site.name)], (h) => [h.file, h.def.start]);
    if (hits.length === 1) return this.found(hits, NAME_CONFIDENCE, "name match, receiver type unknown");
    if (hits.length > 1) return { ...NONE, ambiguous: true, detail: `${hits.length} candidates named ${site.name}, receiver type unknown` };
    return NONE;
  }

  /** Top-level definitions named name in files (Python: the last definition wins). */
  private topLevel(p: ParsedFile, files: readonly string[], name: string, args: number): ClassRef[] {
    return this.pick(p, this.find(files, (d) => d.qualified === name || d.qualified.startsWith(`${name}@`)), args);
  }

  /** The definitions among same-name hits a call with args arguments means. */
  private pick(p: ParsedFile, found: ClassRef[], args: number): ClassRef[] {
    let hits = found;
    if (hits.length > 1 && p.lang === "python") hits = [hits.reduce((a, b) => (b.def.start > a.def.start && b.file === a.file ? b : a))];
    if (hits.length > 1) {
      const exact = hits.filter((h) => h.def.params === args);
      if (exact.length > 0) hits = exact;
    }
    return hits;
  }

  private resolve(p: ParsedFile, site: Site, depth = 0): Resolution {
    if (depth > MAX_INFER_DEPTH) return NONE;
    const { recv, name, pos } = site;
    const one = (hits: ClassRef[], confidence: number, detail: string): Resolution | null => {
      if (hits.length === 0) return null;
      if (hits.length === 1) return this.found(hits, confidence, detail);
      return { ...NONE, ambiguous: true, detail: `${hits.length} candidates named ${name}` };
    };
    if (site.isNew) {
      const found = this.findClass(p, name, pos);
      return one(found.refs, TYPED_CONFIDENCE, "constructor") ?? (found.ext !== null ? this.ext(found.ext, name, TYPED_CONFIDENCE, "constructor (external)") : NONE);
    }
    if (recv === null) {
      if (site.opaque) return this.byName(p, site);
      const local = this.localAt(p, name, pos);
      // a call through a local variable holding a function value
      if (local && !local.global) return NONE;
      const encl = this.enclosing(p, pos);
      if (IMPLICIT_THIS.has(p.lang) && encl && (encl.kind === "method" || encl.kind === "class")) {
        const owner = this.ownerAt(p, pos);
        if (owner) {
          const r = this.viaMembers(owner, site, 1, false, depth);
          if (r.targets.length > 0) return r;
        }
      }
      const binding = p.bindings.get(name);
      if (binding?.kind === "name") {
        const hits = this.topLevel(p, binding.files, binding.name, site.args);
        return one(hits, TYPED_CONFIDENCE, "imported name") ?? (binding.ext !== null ? this.ext(binding.ext, binding.name, TYPED_CONFIDENCE, "imported name (external)") : NONE);
      }
      const lexical =
        one(this.topLevel(p, [p.file], name, site.args), TYPED_CONFIDENCE, "same file") ??
        one(
          this.find([p.file], (d) => d.name === name && d.kind === "function" && encl !== null && d.start > encl.start && d.end <= encl.end),
          TYPED_CONFIDENCE,
          "nested function",
        ) ??
        one(this.pick(p, this.inPackage(p, "qualified", name), site.args), TYPED_CONFIDENCE, "same package") ??
        // C and C++ functions share one namespace: a local #include declares what its header (or the source beside it) defines
        (p.lang === "c" || p.lang === "cpp" ? one(this.topLevel(p, this.starFiles(p), name, site.args), TYPED_CONFIDENCE, "declared by an include") : null) ??
        one(this.topLevel(p, this.starFiles(p), name, site.args), NAME_CONFIDENCE, "name match in a wildcard import");
      return lexical ?? NONE;
    }
    if (recv.k === "self" || recv.k === "super") {
      const owner = this.ownerAt(p, pos);
      if (!owner) return this.byName(p, site);
      const r = this.viaMembers(owner, site, 1, recv.k === "super", depth);
      return r.targets.length > 0 || r.module !== null ? r : recv.k === "self" ? this.byName(p, site) : NONE;
    }
    const v = this.typeOf(p, recv, depth + 1);
    if (!v) return this.byName(p, site);
    const typed = this.viaValue(p, v, site, depth);
    const receiverType = v.k === "class" ? v.ref.def.name : v.k === "ext" && v.value && v.type !== null ? v.type.slice(v.type.lastIndexOf(".") + 1) : undefined;
    return receiverType === undefined ? typed : { ...typed, receiverType };
  }

  private viaValue(p: ParsedFile, v: Val, site: Site, depth: number): Resolution {
    const { name } = site;
    const one = (hits: ClassRef[], confidence: number, detail: string): Resolution | null => {
      if (hits.length === 0) return null;
      if (hits.length === 1) return this.found(hits, confidence, detail);
      return { ...NONE, ambiguous: true, detail: `${hits.length} candidates named ${name}` };
    };
    switch (v.k) {
      case "module": {
        // a Lua module is the table its file returns
        for (const f of p.lang === "lua" ? v.files : []) {
          const table = this.exists(f) ? this.file(f).moduleTable : null;
          const cls = table === null ? [] : this.find([f], (d) => d.kind === "class" && d.qualified === table);
          if (cls.length === 1) {
            const r = this.viaMembers(cls[0]!, site, 1, false, depth);
            if (r.targets.length > 0) return { ...r, detail: "module member" };
          }
        }
        const hits = this.topLevel(p, v.files, name, site.args);
        return one(hits, TYPED_CONFIDENCE, "module member") ?? (v.ext !== null ? this.ext(v.ext, name, TYPED_CONFIDENCE, "module member (external)") : NONE);
      }
      case "ext":
        // a value of an unknown external type still binds the call to its module (for the effect catalog)
        if (v.type === null) return { ...NONE, module: v.module, detail: "external value" };
        return this.ext(v.module, `${v.type}.${name}`, Math.min(TYPED_CONFIDENCE, v.conf), v.value ? "external type" : "external module member");
      case "class": {
        const r = this.viaMembers(v.ref, site, v.conf, false, depth);
        if (r.targets.length > 0 || r.module !== null) return r;
        if (v.static && name === "new") return this.found([v.ref], Math.min(TYPED_CONFIDENCE, v.conf), "constructor");
        return NONE;
      }
    }
  }

  /** "overrides" edges from methods to the member they implement in declared bases, plus structural ones (see structuralOverrides). */
  private overrides(p: ParsedFile): Override[] {
    const out: Override[] = p.lang === "go" || p.lang === "python" ? this.structuralOverrides(p) : [];
    if (p.lang === "go") return out;
    for (const d of p.defs) {
      if (d.kind !== "method" || d.owner === null) continue;
      const owner = p.defs.find((x) => x.kind === "class" && x.qualified === d.owner);
      const ref: ClassRef = owner ? { file: p.file, def: owner } : (this.ownerAt(p, d.start) ?? { file: p.file, def: d });
      const traits = p.scopes.traitImpls.filter((t) => t.start <= d.start && d.end <= t.end).map((t) => this.resolveType(p, t.trait, d.start, 1));
      const bases = [...(owner ? this.bases(ref, 0) : []), ...traits].filter((b): b is Extract<Val, { k: "class" }> => b !== null && b.k === "class");
      for (const b of bases) {
        const m = this.members(b.ref, d.name, d.params, 1);
        for (const h of m.hits) {
          out.push({ fromId: symbolId(p.file, d.qualified), toId: symbolId(h.file, h.def.qualified), line: d.range.startLine, confidence: TYPED_CONFIDENCE, detail: `overrides ${h.def.qualified}` });
        }
      }
    }
    return out;
  }

  /**
   * Go interfaces and Python Protocols are satisfied structurally. A file gets an "overrides" edge from each method of a type it
   * declares to the methods of every interface in it or its dependencies whose method set the type covers
   * (own methods plus those promoted from embedded project types), and, for each interface it declares, from
   * the types of its dependencies that do not depend on it (those find the interface themselves). So every
   * edge is derived from the file's dependency closure and is rebuilt when any input changes.
   */
  private structuralOverrides(p: ParsedFile): Override[] {
    const deps = this.dependencies(p.file).filter((f) => languageOf(f) === p.lang);
    const typesIn = (files: readonly string[]) => files.flatMap((f) => this.file(f).defs.filter((d) => d.kind === "class").map((def) => ({ file: f, def })));
    const own = typesIn([p.file]);
    const pairs: [ClassRef, ClassRef][] = [];
    const ifaces = typesIn([p.file, ...deps]).filter((t) => t.def.cls?.iface);
    for (const t of own) if (!t.def.cls?.iface) for (const i of ifaces) pairs.push([t, i]);
    for (const i of own) {
      if (!i.def.cls?.iface) continue;
      for (const t of typesIn(deps)) {
        if (t.def.cls?.iface || this.dependencies(t.file).includes(p.file)) continue;
        pairs.push([t, i]);
      }
    }
    const sets = new Map<string, Map<string, ClassRef>>();
    const methodSet = (t: ClassRef, seen: Set<string> = new Set()): Map<string, ClassRef> => {
      const key = symbolId(t.file, t.def.qualified);
      const cached = sets.get(key);
      if (cached) return cached;
      const out = new Map<string, ClassRef>();
      if (seen.has(key)) return out;
      seen.add(key);
      for (const m of this.packageMethods(t, p.lang)) if (!out.has(m.def.name)) out.set(m.def.name, m);
      for (const base of this.bases(t, 0)) {
        if (base.k !== "class") continue;
        for (const [n, m] of methodSet(base.ref, seen)) if (!out.has(n)) out.set(n, m);
      }
      sets.set(key, out);
      return out;
    };
    const out: Override[] = [];
    for (const [t, i] of pairs) {
      const wanted = methodSet(i);
      if (wanted.size === 0) continue;
      const have = methodSet(t);
      if (![...wanted.keys()].every((n) => have.has(n))) continue;
      // a nominal subclass already gets its edges from its declared bases
      if (this.lineage(t, 0).some((c) => c.ref.file === i.file && c.ref.def.qualified === i.def.qualified)) continue;
      for (const [n, im] of wanted) {
        const m = have.get(n)!;
        out.push({
          fromId: symbolId(m.file, m.def.qualified),
          toId: symbolId(im.file, im.def.qualified),
          line: m.def.range.startLine,
          confidence: DISPATCH_CONFIDENCE,
          detail: `${t.def.qualified} implements ${i.def.qualified} (method set)`,
        });
      }
    }
    return out;
  }
}

/** Languages whose files see the declarations of the other files of their directory (a package or module) without imports. */
const PACKAGE_EXT: Partial<Record<SyntaxLanguage, string>> = { go: ".go", java: ".java", csharp: ".cs", kotlin: ".kt", scala: ".scala", swift: ".swift" };

const JVM_LANGUAGES: ReadonlySet<SyntaxLanguage> = new Set(["java", "kotlin", "scala"]);
/** A Java package path: two or more lowercase segments (java.io, org.acme.util). */
const JAVA_PACKAGE = /^[a-z_][\w$]*(\.[a-z_][\w$]*)+$/;
/** Classes of java.lang that code names without an import (the package is implicit). */
const JAVA_LANG: ReadonlySet<string> = new Set([
  "Boolean", "Byte", "Character", "CharSequence", "Class", "Double", "Float", "Integer", "Iterable", "Long", "Math", "Number",
  "Object", "Process", "ProcessBuilder", "Runtime", "Short", "String", "StringBuffer", "StringBuilder", "System", "Thread",
]);
/** A package directory in a Maven/Gradle source set: module prefix, set name, language directory, package path. */
const JVM_SOURCE_SET = /^(.*\/)?src\/([^/]+)\/(java|kotlin|scala)\/(.+)$/;

function dirOf(file: string): string {
  return file.includes("/") ? file.slice(0, file.lastIndexOf("/")) : "";
}

function push(m: Map<string, string[]>, k: string, v: string): void {
  const list = m.get(k);
  if (list) list.push(v);
  else m.set(k, [v]);
}

/**
 * A project's files by directory and the package siblings each file sees without imports (Go, Java, ...). It
 * follows from the file listing alone, so it needs no grammar or parse.
 */
export class PackageLayout {
  private readonly byDir = new Map<string, string[]>();
  private readonly dirFiles = new Map<string, string[]>();

  constructor(files: readonly string[]) {
    for (const f of [...files].sort()) push(this.byDir, dirOf(f), f);
  }

  /** Every directory holding a file, in path order. */
  dirs(): Iterable<string> {
    return this.byDir.keys();
  }

  /** Sorted files of a directory with an extension (the caller must not mutate the list). */
  filesIn(dir: string, ext: string): readonly string[] {
    const key = `${dir}\0${ext}`;
    let out = this.dirFiles.get(key);
    if (!out) {
      out = (this.byDir.get(dir) ?? []).filter((f) => f.endsWith(ext));
      this.dirFiles.set(key, out);
    }
    return out;
  }

  /**
   * Files of the package in a directory: its files of the extension, and for a JVM source set other than main
   * (Maven/Gradle src/test/java/p) those of the same package in the module's main set, which it is compiled against.
   */
  packageFiles(lang: SyntaxLanguage, dir: string, ext: string): readonly string[] {
    const own = this.filesIn(dir, ext);
    const set = JVM_LANGUAGES.has(lang) ? JVM_SOURCE_SET.exec(dir) : null;
    if (set === null || set[2] === "main") return own;
    const main = this.filesIn(`${set[1] ?? ""}src/main/${set[3]}/${set[4]}`, ext);
    return main.length === 0 ? own : [...own, ...main].sort();
  }

  /** Sorted files of the file's package it sees without imports. */
  siblings(file: string, lang: SyntaxLanguage): readonly string[] {
    const ext = PACKAGE_EXT[lang];
    if (ext === undefined) return [];
    return this.packageFiles(lang, dirOf(file), ext).filter((f) => isSibling({ file, lang }, f));
  }
}

/** True when f, a file of p's package directory, is a package sibling of p (a Go non-test file does not see _test.go files). */
function isSibling(p: { file: string; lang: SyntaxLanguage }, f: string): boolean {
  return f !== p.file && (p.lang !== "go" || p.file.endsWith("_test.go") || !f.endsWith("_test.go"));
}

/** An "overrides" edge found by the scope resolver. */
interface Override {
  fromId: string;
  toId: string;
  line: number;
  confidence: number;
  detail: string;
}

function siteOf(call: Call): Site {
  return { recv: call.recv, opaque: call.opaque, name: call.callee, pos: call.pos, args: call.args.length, isNew: call.isNew };
}

/** "a.b.c" as a name/field chain (self names become self). */
function dottedExpr(text: string | null, pos: number, selfNames: readonly string[] = []): Expr | null {
  if (text === null) return null;
  const segs = text.split(/\.|::|\\|->/).filter((s) => s !== "");
  if (segs.length === 0) return null;
  let e: Expr = selfNames.includes(segs[0]!) ? { k: "self", pos } : { k: "name", name: segs[0]!, pos };
  for (const s of segs.slice(1)) e = { k: "field", of: e, name: s, pos };
  return e;
}

function dottedText(e: Expr): string | null {
  if (e.k === "name") return e.name;
  if (e.k === "field") {
    const of = dottedText(e.of);
    return of === null ? null : `${of}.${e.name}`;
  }
  return null;
}

/** A value with its inference confidence capped (module bindings carry none). */
function lowered(v: Val, conf: number): Val {
  return v.k === "module" ? v : { ...v, conf: Math.min(v.conf, conf) };
}

function sameVal(a: Val, b: Val): boolean {
  if (a.k !== b.k) return false;
  if (a.k === "class" && b.k === "class") return a.ref.file === b.ref.file && a.ref.def.qualified === b.ref.def.qualified && a.static === b.static;
  if (a.k === "ext" && b.k === "ext") return a.module === b.module && a.type === b.type && a.value === b.value;
  return a.k === "module" && b.k === "module" && a.files.join() === b.files.join() && a.ext === b.ext;
}

/** Version of the import-resolution inputs outside the file graph (go.mod, Cargo.toml) for the Merkle salt. */
export function syntaxSaltInputs(files: readonly string[]): string[] {
  return files.filter((f) => /(^|\/)(go\.mod|Cargo\.toml)$/.test(f)).sort();
}
