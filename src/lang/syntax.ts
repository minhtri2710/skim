import { readFileSync } from "node:fs";
import type { Node } from "@vscode/tree-sitter-wasm";
import {
  MODULE_NAME,
  moduleId,
  sha256,
  symbolId,
  type EdgeFact,
  type EdgeKind,
  type EffectFact,
  type EntryPointFact,
  type Range,
  type SymbolFact,
  type SymbolKind,
} from "../model.ts";
import { sortBy } from "../sort.ts";
import { argsOf, decoratorOf, type Arg } from "./args.ts";
import { matchEffect, matchEntries, type Catalog, type EntryMatch, type EntryView } from "./catalog.ts";
import { languageOf, type SyntaxLanguage } from "./registry.ts";
import { SPECS, type LanguageSpec } from "./specs.ts";
import type { Grammars } from "./treesitter.ts";

/** Confidence of a call edge resolved by name to one candidate, and to one of several. */
export const SYNTAX_CONFIDENCE = 0.6;
export const AMBIGUOUS_CONFIDENCE = 0.4;
/** Confidence of an import resolved from its literal path. */
const IMPORT_CONFIDENCE = 0.9;
/** Confidence of an effect or entry point matched by name in a file that imports the matched module. */
const IMPORTED_MATCH_CONFIDENCE = 0.8;

interface Def {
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
  /** Python decorators and Java annotations, in source order. */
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
  callee: string;
  receiver: string | null;
  isNew: boolean;
  /** Index of the innermost definition containing the call, or -1 for module level. */
  def: number;
  range: Range;
  args: Arg[];
}

/** Everything one parse of a file yields; the tree itself is freed right after. */
interface ParsedFile {
  file: string;
  lang: SyntaxLanguage;
  lines: number;
  lastCol: number;
  defs: Def[];
  imports: Import[];
  calls: Call[];
}

export interface SyntaxFacts {
  symbols: SymbolFact[];
  edges: EdgeFact[];
  effects: EffectFact[];
  entryPoints: EntryPointFact[];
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
 * to project files from their literal paths, and calls resolved by name (same file, then same package,
 * then imported files, then the imported external module). Files are parsed once and cached.
 */
export class SyntaxProject {
  private readonly parsed = new Map<string, ParsedFile>();
  private readonly fileSet: Set<string>;
  private readonly byDir = new Map<string, string[]>();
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
    for (const f of files) {
      const d = f.includes("/") ? f.slice(0, f.lastIndexOf("/")) : "";
      const list = this.byDir.get(d);
      if (list) list.push(f);
      else this.byDir.set(d, [f]);
    }
  }

  private file(file: string): ParsedFile {
    let p = this.parsed.get(file);
    if (!p) {
      p = this.parse(file);
      this.parsed.set(file, p);
    }
    return p;
  }

  /** Project files a file depends on: resolved imports plus same-package files (Go, Java). */
  dependencies(file: string): string[] {
    const p = this.file(file);
    const out = new Set<string>([...p.imports.flatMap((i) => i.files), ...this.packageSiblings(p)]);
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
      },
      ...p.defs.map((d) => ({ id: symbolId(file, d.qualified), kind: d.kind, name: d.name, file, range: d.range, exported: d.exported, signature: d.signature, bodyHash: d.bodyHash })),
    ];
    const edges = new Map<string, EdgeFact>();
    const add = (fromId: string, toId: string, kind: EdgeKind, line: number, confidence: number, detail: string) => {
      const key = `${fromId}|${toId}|${kind}|${line}`;
      if (!edges.has(key)) edges.set(key, { fromId, toId, kind, provenance: { source: "syntax", file, startLine: line, endLine: line, confidence, detail } });
    };
    for (const imp of p.imports) {
      for (const f of imp.files) add(mod, moduleId(f), "imports", imp.line, IMPORT_CONFIDENCE, imp.specifier);
      if (imp.files.length === 0) {
        if (imp.ext !== null) add(mod, `ext:${imp.ext}#${MODULE_NAME}`, "imports", imp.line, IMPORT_CONFIDENCE, `${imp.specifier} (external)`);
        else add(mod, `unresolved:${imp.specifier}`, "imports", imp.line, 0.5, `unresolved ${imp.specifier}`);
      }
    }
    for (const call of p.calls) {
      const fromId = call.def < 0 ? mod : symbolId(file, p.defs[call.def]!.qualified);
      const targets = this.resolveCall(p, call);
      const confidence = targets.length > 1 ? AMBIGUOUS_CONFIDENCE : SYNTAX_CONFIDENCE;
      const detail = targets.length > 1 ? `name match, ${targets.length} candidates` : "name match";
      for (const t of targets) {
        if (t.id === fromId) continue;
        add(fromId, t.id, call.isNew || t.kind === "class" ? "instantiates" : "calls", call.line, confidence, detail);
      }
    }
    const { effects, entryPoints } = this.behavior(p, (fromId, toId, kind, line, detail) => add(fromId, toId, kind, line, IMPORTED_MATCH_CONFIDENCE, detail));
    return {
      symbols: sortBy(symbols, (s) => [s.range.startLine, s.range.startCol, s.id]),
      edges: sortBy([...edges.values()], (e) => [e.fromId, e.toId, e.kind, e.provenance.startLine]),
      effects,
      entryPoints,
    };
  }

  // ------------------------------------------------------------------ effects and entry points

  /** Effects of calls and entry points of decorated definitions and registering calls, matched by the catalog. */
  private behavior(
    p: ParsedFile,
    addEdge: (fromId: string, toId: string, kind: EdgeKind, line: number, detail: string) => void,
  ): { effects: EffectFact[]; entryPoints: EntryPointFact[] } {
    const file = p.file;
    const mod = moduleId(file);
    const bindings = this.bindings(p);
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

    for (const call of p.calls) {
      const fromId = idOf(call.def);
      const root = call.receiver?.split(/[.([]/)[0] ?? call.callee;
      const receiverModule = bindings.get(root)?.ext ?? null;
      const effect = matchEffect(this.catalog, { language: p.lang, callee: call.callee, receiver: call.receiver, receiverModule, modules, args: call.args });
      if (effect) {
        const gated = modules.length > 0 ? IMPORTED_MATCH_CONFIDENCE : SYNTAX_CONFIDENCE;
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
              source: "syntax",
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
          ? this.resolveCall(p, { ...call, callee: handlerArg.ref.name, receiver: handlerArg.ref.receiver, isNew: false })
              .map((t) => t.id)
              .filter((id) => !id.startsWith("ext:"))
          : [];
        // an inline handler is not a symbol: the registering symbol stands for it
        if (handlers.length === 0) addEntry(fromId, m, call.range.startLine, null, SYNTAX_CONFIDENCE);
        for (const h of handlers) addEntry(h, m, call.range.startLine, fromId, IMPORTED_MATCH_CONFIDENCE);
      }
    }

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

  private bindings(p: ParsedFile): Map<string, Binding> {
    const out = new Map<string, Binding>();
    for (const imp of p.imports) for (const [local, b] of imp.bindings) out.set(local, b);
    return out;
  }

  // ------------------------------------------------------------------ parsing

  private parse(file: string): ParsedFile {
    const lang = languageOf(file) as SyntaxLanguage;
    const spec = SPECS[lang];
    const text = readFileSync(this.absPath(file), "utf8");
    const tree = this.grammars.parse(lang, text);
    try {
      const root = tree.rootNode;
      const defs = this.definitions(lang, spec, root);
      const lines = text.split(/\r?\n/);
      return {
        file,
        lang,
        lines: lines.length,
        lastCol: (lines[lines.length - 1] ?? "").length + 1,
        defs,
        imports: this.imports(file, lang, spec, root),
        calls: this.calls(lang, spec, root, defs),
      };
    } finally {
      tree.delete();
    }
  }

  private definitions(lang: SyntaxLanguage, spec: LanguageSpec, root: Node): Def[] {
    interface Raw { node: Node; nameNode: Node; role: "class" | "function" | "container" }
    const seen = new Set<string>();
    const raws: Raw[] = [];
    for (const m of this.grammars.query(lang, spec.definitions).matches(root)) {
      const node = m.captures.find((c) => c.name === "class" || c.name === "function" || c.name === "container");
      const nameNode = m.captures.find((c) => c.name === "name")?.node;
      if (!node || !nameNode) continue;
      const key = `${node.node.startIndex}:${node.node.endIndex}`;
      if (seen.has(key)) continue;
      seen.add(key);
      raws.push({ node: node.node, nameNode, role: node.name as Raw["role"] });
    }
    const sorted = sortBy(raws, (r) => [r.node.startIndex, -r.node.endIndex]);
    const out: Def[] = [];
    const used = new Set<string>();
    // stack of enclosing raws with their qualified names
    const stack: { raw: Raw; qualified: string; role: Raw["role"] }[] = [];
    const defIndex = new Map<Raw, number>();
    for (const raw of sorted) {
      while (stack.length > 0 && stack[stack.length - 1]!.raw.node.endIndex <= raw.node.startIndex) stack.pop();
      const parent = stack[stack.length - 1];
      const segments = raw.nameNode.text.split(/::|\\/).map((s) => s.trim()).filter((s) => s !== "");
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
      if (used.has(qualified)) qualified = `${qualified}@${raw.node.startPosition.row + 1}`;
      used.add(qualified);
      const inClass = ownerType !== null || (parent !== undefined && parent.role !== "function") || segments.length > 1;
      const kind: SymbolKind = raw.role === "class" ? "class" : inClass ? "method" : "function";
      const owner = kind === "method" ? qualified.slice(0, qualified.length - name.length - 1) || null : null;
      const nestedInFunction = stack.some((s) => s.role === "function");
      const body = raw.node.childForFieldName(spec.bodyField);
      const head = body ? raw.node.text.slice(0, body.startIndex - raw.node.startIndex) : raw.node.text.split("\n")[0]!;
      defIndex.set(raw, out.length);
      out.push({
        qualified,
        name,
        kind,
        range: rangeOf(raw.node),
        start: raw.node.startIndex,
        end: raw.node.endIndex,
        exported: !nestedInFunction && spec.exported(raw.node, name),
        signature: collapse(head).replace(/[{:]$/, "").trim().slice(0, 200),
        bodyHash: "",
        owner,
        decorators: this.decorators(raw.node),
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
      d.bodyHash = sha256(tokens.join(" "));
    }
    return out;
  }

  /** Python decorators (on the enclosing decorated_definition) and Java annotations (in the modifiers). */
  private decorators(node: Node): { name: string; args: Arg[] }[] {
    const holders = node.parent?.type === "decorated_definition" ? [node.parent] : node.namedChildren.filter((c): c is Node => c !== null && c.type === "modifiers");
    return holders.flatMap((h) => h.namedChildren.map((c) => (c ? decoratorOf(c) : null)).filter((d): d is { name: string; args: Arg[] } => d !== null));
  }

  private calls(lang: SyntaxLanguage, spec: LanguageSpec, root: Node, defs: readonly Def[]): Call[] {
    const out: Call[] = [];
    const seen = new Set<string>();
    for (const m of this.grammars.query(lang, spec.calls).matches(root)) {
      const call = m.captures.find((c) => c.name === "call")?.node;
      const callee = m.captures.find((c) => c.name === "callee")?.node;
      if (!call || !callee) continue;
      const key = `${call.startIndex}:${callee.startIndex}`;
      if (seen.has(key)) continue;
      seen.add(key);
      const parent = callee.parent;
      let receiver: Node | null = null;
      if (parent && !parent.equals(call)) {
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
      out.push({
        line: call.startPosition.row + 1,
        startCol: call.startPosition.column + 1,
        callee: calleeText,
        receiver: receiver ? collapse(receiver.text) : null,
        isNew: m.captures.some((c) => c.name === "new"),
        def,
        range: rangeOf(call),
        args: argsOf(call.childForFieldName("arguments")),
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
          out.push({ line, specifier: spec, files: found, ext: found.length === 0 ? spec : null, bindings: [], star: true });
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

  private filesIn(dir: string, ext: string): string[] {
    return (this.byDir.get(dir) ?? []).filter((f) => f.endsWith(ext)).sort();
  }

  /** Project files whose path ends with the given relative path. */
  private suffixMatch(rel: string): string[] {
    return [...this.fileSet].filter((f) => f === this.prefix + rel || f.endsWith(`/${rel}`)).sort();
  }

  /** Directories whose path ends with the given relative path. */
  private dirSuffixMatch(rel: string): string[] {
    return [...this.byDir.keys()].filter((d) => d === this.prefix + rel || d.endsWith(`/${rel}`)).sort();
  }

  private pythonModule(file: string, dots: number, dotted: string): string[] {
    const path = dotted.split(".").filter((s) => s !== "").join("/");
    const bases: string[] = [];
    if (dots > 0) {
      let dir = file.includes("/") ? file.slice(0, file.lastIndexOf("/")) : "";
      for (let i = 1; i < dots; i++) dir = dir.includes("/") ? dir.slice(0, dir.lastIndexOf("/")) : "";
      bases.push(dir);
    } else {
      bases.push(this.prefix.replace(/\/$/, ""), `${this.prefix}src`);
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

  private namespaceImport(ns: string, ext: string, line: number): Import {
    const alias = /^(\w+)\s*=\s*(.+)$/.exec(ns);
    const path = (alias ? alias[2]! : ns).trim();
    const dirs = this.dirSuffixMatch(path.split(".").join("/"));
    const files = dirs.flatMap((d) => this.filesIn(d, ext));
    const external = files.length === 0 ? path : null;
    const bindings: [string, Binding][] = alias ? [[alias[1]!, { kind: "module", files, ext: external }]] : [];
    return { line, specifier: path, files, ext: external, bindings, star: !alias };
  }

  // ------------------------------------------------------------------ call resolution

  private packageSiblings(p: ParsedFile): string[] {
    if (p.lang !== "go" && p.lang !== "java") return [];
    const dir = p.file.includes("/") ? p.file.slice(0, p.file.lastIndexOf("/")) : "";
    const ext = p.lang === "go" ? ".go" : ".java";
    return this.filesIn(dir, ext).filter((f) => f !== p.file && (p.lang !== "go" || f.endsWith("_test.go") === p.file.endsWith("_test.go") || !f.endsWith("_test.go")));
  }

  private defsOf(file: string): Def[] {
    return this.exists(file) && SPECS[languageOf(file) as SyntaxLanguage] !== undefined ? this.file(file).defs : [];
  }

  private lookup(files: readonly string[], match: (d: Def) => boolean): { id: string; kind: SymbolKind }[] {
    const out: { id: string; kind: SymbolKind }[] = [];
    for (const f of files) for (const d of this.defsOf(f)) if (match(d)) out.push({ id: symbolId(f, d.qualified), kind: d.kind });
    return out;
  }

  private resolveCall(p: ParsedFile, call: Call): { id: string; kind: SymbolKind }[] {
    const spec = SPECS[p.lang];
    const self = [p.file];
    const bindings = this.bindings(p);
    const imported = [...new Set(p.imports.filter((i) => i.star || i.bindings.length === 0).flatMap((i) => i.files))].sort();
    const siblings = this.packageSiblings(p);
    const enclosing = call.def >= 0 ? p.defs[call.def]! : null;
    const ownerClass = enclosing ? (enclosing.kind === "class" ? enclosing.qualified : enclosing.owner) : null;
    const topLevel = (name: string) => (d: Def) => d.qualified === name || d.qualified.startsWith(`${name}@`);
    const ext = (module: string, name: string) => [{ id: `ext:${module}#${name}`, kind: "function" as SymbolKind }];
    const tiers = (...lists: (() => { id: string; kind: SymbolKind }[])[]) => {
      for (const list of lists) {
        const hit = list();
        if (hit.length > 0) return hit;
      }
      return [];
    };
    const { receiver, callee } = call;
    if (receiver === null || spec.selfNames.includes(receiver)) {
      const binding = receiver === null ? bindings.get(callee) : undefined;
      return tiers(
        () => (ownerClass ? this.lookup(self, topLevel(`${ownerClass}.${callee}`)) : []),
        () => (receiver !== null ? this.lookup(self, (d) => d.kind === "method" && d.name === callee) : []),
        () => {
          if (!binding) return [];
          if (binding.kind === "name") {
            const hit = this.lookup(binding.files, topLevel(binding.name));
            return hit.length > 0 || binding.ext === null ? hit : ext(binding.ext, binding.name);
          }
          return [];
        },
        () => this.lookup(self, topLevel(callee)),
        () => (receiver === null ? this.lookup(self, (d) => d.name === callee && d.kind !== "method") : []),
        () => this.lookup(siblings, topLevel(callee)),
        () => this.lookup(imported, topLevel(callee)),
      );
    }
    const binding = bindings.get(receiver);
    if (binding?.kind === "module") {
      const hit = this.lookup(binding.files, topLevel(callee));
      return hit.length > 0 || binding.ext === null ? hit : ext(binding.ext, callee);
    }
    if (binding?.kind === "name") {
      const hit = this.lookup(binding.files, topLevel(`${binding.name}.${callee}`));
      return hit.length > 0 || binding.ext === null ? hit : ext(binding.ext, `${binding.name}.${callee}`);
    }
    // a receiver of unknown type: a method of that name in this file, its package, then any imported file
    const anyImported = [...new Set(p.imports.flatMap((i) => i.files))].sort();
    return tiers(
      () => this.lookup([...self, ...siblings, ...imported], topLevel(`${receiver}.${callee}`)),
      () => this.lookup(self, (d) => d.kind === "method" && d.name === callee),
      () => this.lookup(siblings, (d) => d.kind === "method" && d.name === callee),
      () => this.lookup(anyImported, (d) => d.kind === "method" && d.name === callee),
    );
  }
}

/** Version of the import-resolution inputs outside the file graph (go.mod, Cargo.toml) for the Merkle salt. */
export function syntaxSaltInputs(files: readonly string[]): string[] {
  return files.filter((f) => /(^|\/)(go\.mod|Cargo\.toml)$/.test(f)).sort();
}
