import type { Node } from "@vscode/tree-sitter-wasm";
import type { SymbolFact } from "../model.ts";
import type { Branch, Call, Header, Ref, Span, Stmt, StmtKind, Unit, Write } from "./stmt.ts";
import {
  bodyOf,
  callParts,
  chainText,
  cName,
  cNames,
  DART_STATEMENT,
  dartCallee,
  detachedBody,
  exitKind,
  formatNames,
  isBlock,
  isCall,
  isDetachedBody,
  isGenerator,
  isId,
  named,
  parameterNodes,
  patternNames,
  rootName,
  scalaNames,
  swiftIfParts,
  swiftNames,
  tailValue,
  VOCAB,
  type StatementLanguage,
  type Vocab,
} from "./syntax-lang.ts";

/**
 * Tree-sitter adapter of the statement core: statements by node type, and variables keyed by the scope that binds
 * them (the enclosing function in Python, Ruby and PHP, the enclosing block in the other languages).
 */

/** Containers whose identifiers are all bound by an assignment: a, b = ...; (x, y) in ...; x, err := ...; [$a, $b] = ... */
const PATTERN =
  /^(pattern_list|tuple_pattern|list_pattern|tuple|list|expression_list|as_pattern_target|list_splat_pattern|parenthesized_expression|left_assignment_list|rest_assignment|destructured_left_assignment|list_literal|pair|by_ref|multi_variable_declaration|variable_declaration|tuple_expression)$/;
/** Member accesses through which a write reaches its object. */
const ACCESS = /^(attribute|selector_expression|field_access|field_expression|member_access_expression|nullsafe_member_access_expression|navigation_expression)$/;
/** Rust expressions that are statements of their own when they stand in an expression statement. */
const RUST_COMPOUND = /^(if_expression|match_expression|for_expression|while_expression|loop_expression|block|unsafe_block|return_expression|break_expression|continue_expression)$/;
/** Ruby clauses of a method or begin body that run after (or instead of) its statements. */
const RUBY_CLAUSE = /^(rescue|else|ensure)$/;

function flat(text: string, max: number): string {
  const t = text.replace(/\s+/g, " ").trim();
  return t.length > max ? `${t.slice(0, max - 3)}...` : t;
}

interface Binding {
  name: string;
  start: number;
  /** Reads from here on see the binding: after its declaration in Rust and Kotlin (let x = x + 1 reads the old x). */
  visible: number;
}

/**
 * Variables of one function, lambda or file, keyed by the scope that binds them: the enclosing function in Python,
 * Ruby and PHP (global and nonlocal names are outside; a Ruby block shares its method's variables), the enclosing
 * block elsewhere (the latest binding before the use).
 */
export class Bindings {
  private readonly v: Vocab;
  /** Scope node id -> bindings it holds. */
  private readonly bindings = new Map<number, Binding[]>();
  /** Identifiers that declare a variable (not reads). */
  private readonly declaring = new Set<number>();
  /** Python and PHP: names a function declares global or nonlocal, by function node id. */
  private readonly outer = new Map<number, Set<string>>();

  constructor(
    private readonly lang: StatementLanguage,
    private readonly root: Node,
  ) {
    this.v = VOCAB[lang];
    this.collect(root);
  }

  private isScope(n: Node): boolean {
    return n.id === this.root.id || this.v.scopes.test(n.type) || this.v.functions.has(n.type) || this.v.lambdas.has(n.type);
  }

  /** The node above n for scoping: its parent, or the signature of a Dart method body (they are siblings). */
  private up(n: Node): Node | null {
    return isDetachedBody(this.lang, n) ? n.previousNamedSibling : n.parent;
  }

  /** The scope a binding at n belongs to: the nearest scope above it, within the unit (a Ruby assignment skips blocks). */
  private scopeAbove(n: Node, assignment = false): Node {
    for (let p = this.up(n); p; p = this.up(p)) {
      if (!this.isScope(p)) continue;
      if (assignment && this.lang === "ruby" && this.v.lambdas.has(p.type) && p.id !== this.root.id) continue;
      return p;
    }
    return this.root;
  }

  private visibleFrom(id: Node): number {
    if (this.lang !== "rust" && this.lang !== "kotlin") return id.startIndex;
    let p = id.parent;
    for (let i = 0; p && i < 4; i++, p = p.parent) if (p.type === "let_declaration" || p.type === "property_declaration") return p.endIndex;
    return id.startIndex;
  }

  private bind(id: Node, scope: Node): void {
    this.declaring.add(id.id);
    const list = this.bindings.get(scope.id);
    const b = { name: id.text, start: id.startIndex, visible: this.visibleFrom(id) };
    if (list) list.push(b);
    else this.bindings.set(scope.id, [b]);
  }

  /** Identifiers a binding target names: a, (b, c), *d; the variables of a Rust pattern. */
  patternIds(n: Node | null): Node[] {
    if (!n) return [];
    if (this.lang === "rust") return patternNames(this.lang, n);
    if (this.lang === "swift" && n.type === "pattern") return swiftNames(n);
    if (isId(this.lang, n)) return [n];
    if (PATTERN.test(n.type)) return named(n).flatMap((c) => this.patternIds(c));
    return [];
  }

  private collect(top: Node): void {
    const visit = (n: Node): void => {
      if (this.v.functions.has(n.type) || this.v.lambdas.has(n.type)) {
        for (const p of parameterNodes(this.lang, n)) this.bind(p.name, n);
        if (n.id !== top.id && this.lang === "python") {
          const name = n.childForFieldName("name");
          if (name) this.bind(name, this.scopeAbove(n));
        }
      }
      if (this.lang === "python" && n.type === "class_definition" && n.id !== top.id) {
        const name = n.childForFieldName("name");
        if (name) this.bind(name, this.scopeAbove(n));
      }
      if (n.type === "global_statement" || n.type === "nonlocal_statement" || n.type === "global_declaration") {
        const fn = this.scopeAbove(n);
        const set = this.outer.get(fn.id) ?? new Set<string>();
        for (const id of named(n)) set.add(id.text);
        this.outer.set(fn.id, set);
      }
      const targets = this.v.binds[n.type];
      if (targets) for (const target of targets(n)) for (const id of this.patternIds(target)) this.bind(id, this.scopeAbove(id, true));
      for (const c of named(n)) visit(c);
      const body = detachedBody(this.lang, n);
      if (body) visit(body);
    };
    visit(top);
  }

  /** True when the identifier declares a variable instead of reading one. */
  declares(id: Node): boolean {
    return this.declaring.has(id.id);
  }

  /** Key of the binding an identifier refers to; null when it is bound outside the unit. */
  key(id: Node): string | null {
    return this.keyAt(id.text, id.startIndex, id);
  }

  /** Key of the binding a name at pos inside node refers to (a name inside a format string has no node of its own). */
  keyAt(name: string, pos: number, node: Node): string | null {
    for (let a: Node | null = node; a; a = this.up(a)) {
      if (!this.isScope(a)) continue;
      if (this.v.functionScoped && this.outer.get(a.id)?.has(name)) return null;
      const list = (this.bindings.get(a.id) ?? []).filter((b) => b.name === name);
      if (this.v.functionScoped) {
        if (list.length > 0) return `${name}@${a.startIndex}`;
      } else {
        let best: Binding | undefined;
        for (const b of list) if (b.start <= pos && (b.visible <= pos || b.start === pos) && (!best || b.start > best.start)) best = b;
        if (best) return `${name}@${best.start}`;
      }
      if (a.id === this.root.id) return null;
    }
    return null;
  }
}

class Builder {
  private readonly v: Vocab;
  private readonly scopes: Bindings;

  constructor(
    private readonly lang: StatementLanguage,
    private readonly text: string,
    private readonly root: Node,
  ) {
    this.v = VOCAB[lang];
    this.scopes = new Bindings(lang, root);
  }

  // ---------------------------------------------------------------- reads, writes, calls

  private isRead(id: Node): boolean {
    if (this.scopes.declares(id)) return false;
    if (this.lang === "dart" && dartCallee(id)) return false;
    const p = id.parent;
    if (!p) return true;
    const not = this.v.notRead[p.type];
    return !not || !not(p).some((c) => c.id === id.id);
  }

  /** "request.args" for request.args.get(...), "r.URL" for r.URL.Query(): access chains up to a called member. */
  private access(id: Node): string {
    let n = id;
    for (let p = n.parent; p && ACCESS.test(p.type) && this.v.members[p.type]?.(p)?.id === n.id; p = n.parent) {
      const gp = p.parent;
      if (gp && isCall(this.lang, gp)) {
        const parts = callParts(this.lang, gp);
        if (parts.callee?.id === p.id || parts.receiver?.id === p.id) break;
      }
      n = p;
    }
    return flat(n.text, 60);
  }

  private ref(id: Node): Ref {
    return { key: this.scopes.key(id), name: id.text, access: this.access(id) };
  }

  reads(node: Node | null | undefined): Ref[] {
    const out: Ref[] = [];
    const visit = (n: Node): void => {
      if (this.v.skip.has(n.type) && n.id !== node!.id) return;
      if (isId(this.lang, n)) {
        if (this.isRead(n)) out.push(this.ref(n));
        return;
      }
      for (const name of formatNames(this.lang, n)) out.push({ key: this.scopes.keyAt(name, n.startIndex, n), name, access: name });
      for (const c of named(n)) visit(c);
    };
    if (node) visit(node);
    return out;
  }

  private write(id: Node, kind: Write["kind"], span: Span, at: number, value: (Node | null)[]): Write {
    const key = this.scopes.key(id) ?? `^${id.text}`;
    return { key, name: id.text, kind, start: span.start, end: span.end, at, reads: value.flatMap((x) => this.reads(x)) };
  }

  /** The variables an assignment target writes: bound names, or the object of a member write. */
  private targets(n: Node | null): Node[] {
    if (!n) return [];
    if (isId(this.lang, n)) return [n];
    if (PATTERN.test(n.type)) return named(n).flatMap((c) => this.targets(c));
    if (this.lang === "rust") {
      const names = patternNames(this.lang, n);
      if (names.length > 0) return names;
    }
    const root = rootName(this.lang, n);
    return root ? [root] : [];
  }

  closure(fn: Node, controls: Header[] = []): Branch {
    const params = parameterNodes(this.lang, fn).map((p) => ({ ...this.write(p.name, "param", { start: p.node.startIndex, end: p.node.endIndex }, p.node.startIndex, [p.value]), controls }));
    return { role: "closure", stmts: this.body(fn), params, controls };
  }

  /** Statements of a function or lambda body; an expression body and a tail expression are its return. */
  private body(fn: Node): Stmt[] {
    const body = bodyOf(this.lang, fn);
    if (!body) return [];
    if (!isBlock(this.lang, body)) return [this.simple("return", body)];
    const stmts = this.block(body);
    const tail = tailValue(this.lang, fn, body);
    const last = stmts.at(-1);
    if (tail && last && last.kind === "action" && last.start <= tail.startIndex && tail.endIndex <= last.end) stmts[stmts.length - 1] = { ...last, kind: "return" };
    return stmts;
  }

  private collect(node: Node, span: Span, out: { writes: Write[]; calls: Call[]; closures: Branch[] }): void {
    const v = this.v;
    const visit = (n: Node, controls: Header[]): void => {
      if (n.id !== node.id && (v.functions.has(n.type) || v.lambdas.has(n.type))) {
        out.closures.push(this.closure(n, controls));
        return;
      }
      if (v.skip.has(n.type) && n.id !== node.id) return;
      const assign = v.assigns[n.type]?.(n);
      if (assign) {
        for (const left of assign.left) for (const id of this.targets(left)) out.writes.push({ ...this.write(id, "assign", span, n.startIndex, [n]), controls });
      } else {
        const target = v.updates[n.type]?.(n);
        if (target) for (const id of this.targets(target)) out.writes.push({ ...this.write(id, "assign", span, n.startIndex, [n]), controls });
      }
      if (isCall(this.lang, n)) {
        const parts = callParts(this.lang, n);
        if (parts.receiver && v.mutating.test(parts.member)) {
          const root = rootName(this.lang, parts.receiver);
          if (root) out.writes.push({ ...this.write(root, "assign", span, n.startIndex, [n]), controls });
        }
        // strcpy(dst, src), sprintf(buf, fmt, x): the first argument takes the others
        const dst = v.outFirst?.test(parts.chain) ? rootName(this.lang, parts.positional[0] ?? null) : null;
        if (dst) out.writes.push({ ...this.write(dst, "assign", span, n.startIndex, parts.positional.slice(1)), controls });
        out.calls.push({
          start: n.startIndex,
          end: n.endIndex,
          col: n.startPosition.column + 1,
          text: chainText(this.lang, n),
          callee: flat(parts.display, 60),
          reads: this.reads(n),
          controls,
        });
      }
      const cond = v.conditionals[n.type];
      if (cond) {
        const { condition, branches } = cond(n);
        if (condition) visit(condition, controls);
        const h: Header = { start: n.startIndex, end: n.endIndex, reads: this.reads(condition) };
        for (const b of branches) visit(b, [...controls, h]);
        return;
      }
      for (const c of named(n)) visit(c, controls);
    };
    visit(node, []);
  }

  // ---------------------------------------------------------------- statements

  /** End of a header: the last non-space character before the body. */
  private before(body: Node | null | undefined, fallback: number): number {
    if (!body) return fallback;
    let i = body.startIndex;
    while (i > 0 && /\s/.test(this.text[i - 1]!)) i--;
    return i;
  }

  private stmt(kind: StmtKind, n: Node, headerEnd: number, header: (Node | null | undefined)[], branches: Branch[], extraWrites: Write[] = []): Stmt {
    const span = { start: n.startIndex, end: headerEnd };
    const out = { writes: [...extraWrites], calls: [] as Call[], closures: [] as Branch[] };
    const nodes = header.filter((h): h is Node => h !== null && h !== undefined);
    for (const h of nodes) this.collect(h, span, out);
    return {
      kind,
      start: n.startIndex,
      end: n.endIndex,
      headerEnd,
      reads: nodes.flatMap((h) => this.reads(h)),
      writes: out.writes,
      calls: out.calls,
      branches: [...out.closures, ...branches],
    };
  }

  private simple(kind: StmtKind, n: Node, readFrom: Node | null = n): Stmt {
    return this.stmt(kind, n, n.endIndex, [readFrom], []);
  }

  /** Statements of a block, or of a single statement used as a body. */
  block(n: Node | null | undefined): Stmt[] {
    if (!n) return [];
    if (!isBlock(this.lang, n)) return this.statement(n);
    if (this.lang === "ruby" && named(n).some((c) => c.type === "rescue" || c.type === "ensure")) return [this.rubyTry(n)];
    return named(n).flatMap((c) => this.statement(c));
  }

  private branch(n: Node | null | undefined, role: Branch["role"] = "controlled", params: Write[] = []): Branch {
    return { role, stmts: this.block(n), params };
  }

  private nested(st: Stmt): Branch {
    return { role: "controlled", stmts: [st], params: [] };
  }

  /** A call that never returns (sys.exit, panic!, raise, die), as a statement or in an expression statement. */
  private exits(n: Node): boolean {
    const inner = n.type === "expression_statement" ? named(n) : [n];
    // a Dart call is the last selector of its statement
    const call = this.lang === "dart" ? inner.at(-1) : inner[0];
    if (call && isCall(this.lang, call)) return this.v.exits.test(callParts(this.lang, call).chain);
    // Ruby: raise and exit without arguments are bare identifiers
    return this.lang === "ruby" && n.type === "identifier" && this.v.exits.test(n.text);
  }

  private action(n: Node): Stmt {
    return this.simple(this.exits(n) ? "throw" : "action", n);
  }

  private hidden(n: Node, name: Node | null, closure: Node | null): Stmt {
    const span = { start: n.startIndex, end: n.endIndex };
    const writes = name && isId(this.lang, name) ? [this.write(name, "decl", span, n.startIndex, [])] : [];
    return this.stmt("hidden", n, n.endIndex, closure ? [] : [n], closure ? [this.closure(closure)] : [], writes);
  }

  private jump(n: Node): Stmt[] | undefined {
    const k = exitKind(n);
    if (k === null) return undefined;
    return [k === "jump" ? this.simple("jump", n, null) : this.simple(k, n)];
  }

  statement(n: Node): Stmt[] {
    if (isBlock(this.lang, n)) return this.block(n);
    switch (this.lang) {
      case "python":
        return this.python(n);
      case "go":
        return this.go(n);
      case "java":
        return this.java(n);
      case "rust":
        return this.rust(n);
      case "csharp":
        return this.csharp(n);
      case "kotlin":
        return this.kotlin(n);
      case "ruby":
        return this.ruby(n);
      case "php":
        return this.php(n);
      case "swift":
        return this.swift(n);
      case "scala":
        return this.scala(n);
      case "dart":
        return this.dart(n);
      case "c":
      case "cpp":
        return this.c(n);
    }
  }

  private loopWrites(targets: Node | null, value: Node | null, span: Span): Write[] {
    return this.scopes.patternIds(targets).map((id) => this.write(id, "loop", span, span.start, [value]));
  }

  /** A switch case or match arm: its label from start to end (none for a default), and its statements. */
  private labeled(start: number, end: number | null, labels: readonly Node[], stmts: Stmt[]): Branch {
    const label = end === null ? {} : { label: { start, end, reads: labels.flatMap((l) => this.reads(l)) } };
    return { role: "controlled", stmts, params: [], ...label };
  }

  /** catch (E e) and rescue => e: the handler with the exception it binds; the binding spans at (the whole parameter). */
  private handler(clause: Node, name: Node | null | undefined, body: Node | null | undefined, at: Node | null | undefined = name): Branch {
    const span = at ? { start: at.startIndex, end: at.endIndex } : { start: clause.startIndex, end: clause.startIndex };
    const params = name ? this.scopes.patternIds(name).map((id) => this.write(id, "decl", span, span.start, [])) : [];
    return this.branch(body, "free", params);
  }

  private python(n: Node): Stmt[] {
    const f = (name: string) => n.childForFieldName(name);
    switch (n.type) {
      case "if_statement":
      case "elif_clause": {
        const consequence = f("consequence");
        const alts = n.type === "if_statement" ? n.childrenForFieldName("alternative").filter((c): c is Node => c !== null) : [];
        return [this.pyIf(n, consequence, alts)];
      }
      case "for_statement": {
        const body = f("body");
        const end = this.before(body, n.endIndex);
        const writes = this.loopWrites(f("left"), f("right"), { start: n.startIndex, end });
        const els = f("alternative");
        return [this.stmt("loop", n, end, [f("right")], [this.branch(body), ...(els ? [this.branch(els.childForFieldName("body"))] : [])], writes)];
      }
      case "while_statement": {
        const body = f("body");
        const els = f("alternative");
        return [this.stmt("loop", n, this.before(body, n.endIndex), [f("condition")], [this.branch(body), ...(els ? [this.branch(els.childForFieldName("body"))] : [])])];
      }
      case "try_statement": {
        const body = f("body");
        const branches: Branch[] = [this.branch(body)];
        for (const c of named(n)) {
          if (c.type === "except_clause" || c.type === "except_group_clause") branches.push(this.handler(c, c.descendantsOfType("as_pattern_target")[0], named(c).find((x) => x.type === "block")));
          else if (c.type === "else_clause") branches.push(this.branch(c.childForFieldName("body"), "free"));
          else if (c.type === "finally_clause") branches.push(this.branch(named(c).find((x) => x.type === "block"), "free"));
        }
        return [this.stmt("try", n, this.before(body, n.endIndex), [], branches)];
      }
      case "with_statement": {
        const body = f("body");
        const end = this.before(body, n.endIndex);
        const clause = named(n).find((c) => c.type === "with_clause") ?? null;
        const writes: Write[] = [];
        for (const p of clause?.descendantsOfType("as_pattern") ?? []) {
          if (!p) continue;
          for (const id of this.scopes.patternIds(p.childForFieldName("alias"))) writes.push(this.write(id, "decl", { start: n.startIndex, end }, p.startIndex, [named(p)[0] ?? null]));
        }
        return [this.stmt("action", n, end, [clause], [this.branch(body, "free")], writes)];
      }
      case "match_statement": {
        const body = f("body");
        const branches = named(body)
          .filter((c) => c.type === "case_clause")
          .map((c) => {
            const consequence = c.childForFieldName("consequence");
            return this.labeled(c.startIndex, this.before(consequence, c.endIndex), named(c).filter((x) => x.type !== "block"), this.block(consequence));
          });
        return [this.stmt("decision", n, this.before(body, n.endIndex), [f("subject")], branches)];
      }
      case "raise_statement":
        return [this.simple("throw", n)];
      case "function_definition":
        return [this.hidden(n, f("name"), n)];
      case "class_definition":
        return [this.hidden(n, f("name"), null)];
      case "decorated_definition": {
        const def = f("definition");
        if (!def) return [];
        const st = this.hidden(def, def.childForFieldName("name"), def.type === "function_definition" ? def : null);
        return [{ ...st, start: n.startIndex }];
      }
      case "pass_statement":
      case "import_statement":
      case "import_from_statement":
      case "future_import_statement":
      case "global_statement":
      case "nonlocal_statement":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      default:
        return this.jump(n) ?? [this.action(n)];
    }
  }

  private pyIf(n: Node, consequence: Node | null, alts: Node[]): Stmt {
    const branches: Branch[] = [this.branch(consequence)];
    const [first, ...rest] = alts;
    if (first?.type === "else_clause") branches.push(this.branch(first.childForFieldName("body")));
    else if (first?.type === "elif_clause") branches.push(this.nested(this.pyIf(first, first.childForFieldName("consequence"), rest)));
    return { ...this.stmt("decision", n, this.before(consequence, n.endIndex), [n.childForFieldName("condition")], branches), isIf: true };
  }

  private go(n: Node): Stmt[] {
    const f = (name: string) => n.childForFieldName(name);
    switch (n.type) {
      case "if_statement": {
        const consequence = f("consequence");
        const alt = f("alternative");
        const branches = [this.branch(consequence), ...(alt ? [this.branch(alt)] : [])];
        return [{ ...this.stmt("decision", n, this.before(consequence, n.endIndex), [f("initializer"), f("condition")], branches), isIf: true }];
      }
      case "for_statement": {
        const body = f("body");
        const end = this.before(body, n.endIndex);
        const head = named(n).find((c) => c.id !== body?.id) ?? null;
        if (head?.type === "range_clause") {
          const writes = this.loopWrites(head.childForFieldName("left"), head.childForFieldName("right"), { start: n.startIndex, end });
          return [this.stmt("loop", n, end, [head.childForFieldName("right")], [this.branch(body)], writes)];
        }
        const header = head?.type === "for_clause" ? [head.childForFieldName("initializer"), head.childForFieldName("condition"), head.childForFieldName("update")] : [head];
        return [this.stmt("loop", n, end, header, [this.branch(body)])];
      }
      case "expression_switch_statement":
      case "type_switch_statement":
      case "select_statement": {
        const cases = named(n).filter((c) => /_case$/.test(c.type));
        const header = named(n).filter((c) => !/_case$/.test(c.type));
        const branches = cases.map((c) => {
          const labels = [...c.childrenForFieldName("value"), ...c.childrenForFieldName("type"), ...c.childrenForFieldName("communication")].filter((x): x is Node => x !== null);
          const stmts = named(c).filter((x) => !labels.some((l) => l.id === x.id));
          const end = labels.length > 0 ? labels[labels.length - 1]!.endIndex + 1 : c.startIndex + c.text.indexOf(":") + 1;
          return this.labeled(c.startIndex, c.type === "default_case" ? null : end, labels, stmts.flatMap((s) => this.statement(s)));
        });
        const end = cases[0] ? this.text.lastIndexOf("{", cases[0].startIndex) : n.endIndex;
        return [this.stmt("decision", n, this.before(cases[0], end), header, branches)];
      }
      case "goto_statement":
      case "fallthrough_statement":
        return [this.simple("jump", n, null)];
      case "labeled_statement": {
        const inner = named(n).filter((c) => c.type !== "label_name").pop();
        return inner ? this.statement(inner) : [];
      }
      case "type_declaration":
      case "empty_statement":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      default:
        return this.jump(n) ?? [this.action(n)];
    }
  }

  private java(n: Node): Stmt[] {
    const f = (name: string) => n.childForFieldName(name);
    switch (n.type) {
      case "if_statement": {
        const consequence = f("consequence");
        const alt = f("alternative");
        const cond = f("condition");
        const branches = [this.branch(consequence), ...(alt ? [this.branch(alt)] : [])];
        return [{ ...this.stmt("decision", n, cond ? cond.endIndex : n.endIndex, [cond], branches), isIf: true }];
      }
      case "for_statement": {
        const body = f("body");
        const header = [...n.childrenForFieldName("init"), f("condition"), ...n.childrenForFieldName("update")];
        return [this.stmt("loop", n, this.before(body, n.endIndex), header, [this.branch(body)])];
      }
      case "enhanced_for_statement": {
        const body = f("body");
        const end = this.before(body, n.endIndex);
        const name = f("name");
        const writes = name ? [this.write(name, "loop", { start: n.startIndex, end }, n.startIndex, [f("value")])] : [];
        return [this.stmt("loop", n, end, [f("value")], [this.branch(body)], writes)];
      }
      case "while_statement": {
        const cond = f("condition");
        return [this.stmt("loop", n, cond ? cond.endIndex : n.endIndex, [cond], [this.branch(f("body"))])];
      }
      case "do_statement":
        return [this.stmt("loop", n, n.startIndex + 2, [f("condition")], [this.branch(f("body"))])];
      case "try_statement":
      case "try_with_resources_statement": {
        const body = f("body");
        const branches: Branch[] = [this.branch(body)];
        for (const c of named(n)) {
          if (c.type === "catch_clause") {
            const p = named(c).find((x) => x.type === "catch_formal_parameter");
            branches.push(this.handler(c, p?.childForFieldName("name"), c.childForFieldName("body"), p));
          } else if (c.type === "finally_clause") branches.push(this.branch(named(c).find((x) => x.type === "block"), "free"));
        }
        return [this.stmt("try", n, body ? body.startIndex + 1 : n.endIndex, [f("resources")], branches)];
      }
      case "switch_expression":
      case "switch_statement": {
        const body = f("body");
        const cond = f("condition");
        const branches = named(body).map((g) => {
          const labels = named(g).filter((x) => x.type === "switch_label");
          const rest = named(g).filter((x) => x.type !== "switch_label");
          const last = labels[labels.length - 1];
          const isDefault = labels.length === 1 && labels[0]!.text === "default";
          return this.labeled(g.startIndex, !last || isDefault ? null : last.endIndex + 1, labels, rest.flatMap((s) => this.statement(s)));
        });
        return [this.stmt("decision", n, cond ? cond.endIndex : n.endIndex, [cond], branches)];
      }
      case "expression_statement": {
        const inner = named(n)[0];
        if (inner && inner.type === "switch_expression") return this.statement(inner);
        return [this.simple("action", n)];
      }
      case "yield_statement":
        return [this.simple("return", n)];
      case "labeled_statement": {
        const inner = named(n).filter((c) => c.type !== "identifier").pop();
        return inner ? this.statement(inner) : [];
      }
      case "synchronized_statement": {
        const body = f("body");
        const lock = named(n).find((c) => c.type === "parenthesized_expression") ?? null;
        return [this.stmt("action", n, this.before(body, n.endIndex), [lock], [this.branch(body, "free")])];
      }
      case "local_class_declaration":
      case "class_declaration":
      case "record_declaration":
      case "interface_declaration":
      case "enum_declaration":
        return [this.hidden(n, null, null)];
      case "empty_statement":
      case ";":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      default:
        return this.jump(n) ?? [this.simple("action", n)];
    }
  }

  private rust(n: Node): Stmt[] {
    const f = (name: string) => n.childForFieldName(name);
    switch (n.type) {
      case "expression_statement": {
        const inner = named(n)[0];
        if (inner && RUST_COMPOUND.test(inner.type)) return this.statement(inner);
        return [this.action(n)];
      }
      case "if_expression":
        return [this.rustIf(n)];
      case "match_expression": {
        const body = f("body");
        const arms = named(body).filter((c) => c.type === "match_arm");
        const branches = arms.map((arm) => {
          const value = arm.childForFieldName("value");
          const pattern = arm.childForFieldName("pattern");
          const end = this.before(value, arm.endIndex);
          return this.labeled(arm.startIndex, pattern?.text === "_" ? null : end, pattern ? [pattern] : [], value ? this.block(value) : []);
        });
        return [this.stmt("decision", n, this.before(arms[0], n.endIndex), [f("value")], branches)];
      }
      case "for_expression": {
        const body = f("body");
        const end = this.before(body, n.endIndex);
        return [this.stmt("loop", n, end, [f("value")], [this.branch(body)], this.loopWrites(f("pattern"), f("value"), { start: n.startIndex, end }))];
      }
      case "while_expression": {
        const body = f("body");
        return [this.stmt("loop", n, this.before(body, n.endIndex), [f("condition")], [this.branch(body)])];
      }
      case "loop_expression": {
        const body = f("body");
        return [this.stmt("loop", n, this.before(body, n.endIndex), [], [this.branch(body)])];
      }
      case "unsafe_block":
        return this.block(named(n).find((c) => c.type === "block"));
      case "function_item":
        return [this.hidden(n, f("name"), n)];
      case "struct_item":
      case "enum_item":
      case "trait_item":
      case "impl_item":
      case "union_item":
      case "use_declaration":
      case "mod_item":
      case "macro_definition":
      case "attribute_item":
      case "inner_attribute_item":
      case "type_item":
      case "empty_statement":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      default:
        return this.jump(n) ?? [this.action(n)];
    }
  }

  private rustIf(n: Node): Stmt {
    const consequence = n.childForFieldName("consequence");
    const branches: Branch[] = [this.branch(consequence)];
    const alt = named(n.childForFieldName("alternative"))[0];
    if (alt?.type === "if_expression") branches.push(this.nested(this.rustIf(alt)));
    else if (alt) branches.push(this.branch(alt));
    return { ...this.stmt("decision", n, this.before(consequence, n.endIndex), [n.childForFieldName("condition")], branches), isIf: true };
  }

  private csharp(n: Node): Stmt[] {
    const f = (name: string) => n.childForFieldName(name);
    switch (n.type) {
      case "if_statement": {
        const consequence = f("consequence");
        const alt = f("alternative");
        const branches = [this.branch(consequence), ...(alt ? [this.branch(alt)] : [])];
        return [{ ...this.stmt("decision", n, this.before(consequence, n.endIndex), [f("condition")], branches), isIf: true }];
      }
      case "switch_statement": {
        const sections = named(f("body")).filter((c) => c.type === "switch_section");
        const branches = sections.map((s) => {
          const kids = named(s);
          const labels = kids.filter((c) => !/_statement$|^block$/.test(c.type));
          const stmts = kids.filter((c) => /_statement$|^block$/.test(c.type));
          const last = labels.at(-1);
          const isDefault = s.children[0]?.type === "default";
          return this.labeled(s.startIndex, isDefault || !last ? null : this.text.indexOf(":", last.endIndex) + 1, labels, stmts.flatMap((x) => this.statement(x)));
        });
        return [this.stmt("decision", n, this.before(sections[0], n.endIndex), [f("value")], branches)];
      }
      case "for_statement": {
        const body = f("body");
        const header = [...n.childrenForFieldName("initializer"), f("condition"), ...n.childrenForFieldName("update")];
        return [this.stmt("loop", n, this.before(body, n.endIndex), header, [this.branch(body)])];
      }
      case "foreach_statement": {
        const body = f("body");
        const end = this.before(body, n.endIndex);
        return [this.stmt("loop", n, end, [f("right")], [this.branch(body)], this.loopWrites(f("left"), f("right"), { start: n.startIndex, end }))];
      }
      case "while_statement": {
        const body = f("body");
        return [this.stmt("loop", n, this.before(body, n.endIndex), [f("condition")], [this.branch(body)])];
      }
      case "do_statement":
        return [this.stmt("loop", n, n.startIndex + 2, [f("condition")], [this.branch(f("body"))])];
      case "try_statement": {
        const body = f("body");
        const branches: Branch[] = [this.branch(body)];
        for (const c of named(n)) {
          if (c.type === "catch_clause") {
            const decl = named(c).find((x) => x.type === "catch_declaration");
            branches.push(this.handler(c, decl?.childForFieldName("name"), c.childForFieldName("body")));
          } else if (c.type === "finally_clause") branches.push(this.branch(named(c).find((x) => x.type === "block"), "free"));
        }
        return [this.stmt("try", n, body ? body.startIndex + 1 : n.endIndex, [], branches)];
      }
      case "using_statement":
      case "lock_statement":
      case "fixed_statement": {
        const body = f("body") ?? named(n).at(-1);
        const header = named(n).filter((c) => c.id !== body?.id);
        return [this.stmt("action", n, this.before(body, n.endIndex), header, [this.branch(body, "free")])];
      }
      case "checked_statement":
      case "unsafe_statement":
        return this.block(named(n).find((c) => c.type === "block"));
      case "labeled_statement": {
        const inner = named(n).at(-1);
        return inner && inner.type !== "identifier" ? this.statement(inner) : [];
      }
      case "local_function_statement":
        return [this.hidden(n, f("name"), n)];
      case "goto_statement":
        return [this.simple("jump", n, null)];
      case "yield_statement":
        return [this.simple(/^yield\s+break\b/.test(n.text) ? "jump" : "return", n)];
      case "empty_statement":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      default:
        return this.jump(n) ?? [this.action(n)];
    }
  }

  private kotlin(n: Node): Stmt[] {
    switch (n.type) {
      case "if_expression":
        return [this.kotlinIf(n)];
      case "when_expression": {
        const subject = named(n).find((c) => c.type === "when_subject");
        const entries = named(n).filter((c) => c.type === "when_entry");
        const branches = entries.map((e) => {
          const body = named(e).find((c) => c.type === "control_structure_body");
          const conds = named(e).filter((c) => c.type === "when_condition");
          const last = conds.at(-1);
          return this.labeled(e.startIndex, last ? this.text.indexOf("->", last.endIndex) + 2 : null, conds, this.block(body));
        });
        return [this.stmt("decision", n, this.before(entries[0], n.endIndex), [subject], branches)];
      }
      case "for_statement": {
        const kids = named(n);
        const body = kids.find((c) => c.type === "control_structure_body");
        const target = kids.find((c) => c.type === "variable_declaration" || c.type === "multi_variable_declaration") ?? null;
        const iterated = kids.find((c) => c.id !== target?.id && c.id !== body?.id && c.type !== "annotation") ?? null;
        const end = this.before(body, n.endIndex);
        return [this.stmt("loop", n, end, [iterated], [this.branch(body)], this.loopWrites(target, iterated, { start: n.startIndex, end }))];
      }
      case "while_statement": {
        const body = named(n).find((c) => c.type === "control_structure_body");
        const cond = named(n).find((c) => c.id !== body?.id);
        return [this.stmt("loop", n, this.before(body, n.endIndex), [cond], [this.branch(body)])];
      }
      case "do_while_statement": {
        const body = named(n).find((c) => c.type === "control_structure_body");
        const cond = named(n).find((c) => c.id !== body?.id);
        return [this.stmt("loop", n, n.startIndex + 2, [cond], [this.branch(body)])];
      }
      case "try_expression": {
        const body = named(n).find((c) => c.type === "statements");
        const branches: Branch[] = [this.branch(body)];
        for (const c of named(n)) {
          if (c.type === "catch_block") branches.push(this.handler(c, named(c).find((x) => x.type === "simple_identifier"), named(c).find((x) => x.type === "statements")));
          else if (c.type === "finally_block") branches.push(this.branch(named(c).find((x) => x.type === "statements"), "free"));
        }
        const brace = this.text.indexOf("{", n.startIndex);
        return [this.stmt("try", n, brace >= 0 && brace < n.endIndex ? brace + 1 : n.endIndex, [], branches)];
      }
      case "function_declaration":
        return [this.hidden(n, named(n).find((c) => c.type === "simple_identifier") ?? null, n)];
      case "class_declaration":
      case "object_declaration":
      case "type_alias":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      default:
        return this.jump(n) ?? [this.action(n)];
    }
  }

  private kotlinIf(n: Node): Stmt {
    const bodies = named(n).filter((c) => c.type === "control_structure_body");
    const cond = named(n).find((c) => c.type !== "control_structure_body") ?? null;
    const [consequence, alt] = bodies;
    const branches: Branch[] = [this.branch(consequence)];
    if (alt) branches.push(this.branch(alt));
    return { ...this.stmt("decision", n, this.before(consequence, n.endIndex), [cond], branches), isIf: true };
  }

  private ruby(n: Node): Stmt[] {
    const f = (name: string) => n.childForFieldName(name);
    switch (n.type) {
      case "if":
      case "unless":
      case "elsif":
        return [this.rubyIf(n)];
      case "if_modifier":
      case "unless_modifier":
        return [{ ...this.stmt("decision", n, n.endIndex, [f("condition")], [{ role: "controlled", stmts: this.block(f("body")), params: [] }]), isIf: true }];
      case "while":
      case "until": {
        const body = f("body");
        return [this.stmt("loop", n, this.before(body, n.endIndex), [f("condition")], [this.branch(body)])];
      }
      case "while_modifier":
      case "until_modifier":
        return [this.stmt("loop", n, n.endIndex, [f("condition")], [{ role: "controlled", stmts: this.block(f("body")), params: [] }])];
      case "for": {
        const body = f("body");
        const end = this.before(body, n.endIndex);
        const value = f("value");
        return [this.stmt("loop", n, end, [value], [this.branch(body)], this.loopWrites(f("pattern"), value, { start: n.startIndex, end }))];
      }
      case "case":
      case "case_match": {
        const clauses = named(n).filter((c) => c.type === "when" || c.type === "in_clause" || c.type === "else");
        const branches = clauses.map((c) => {
          if (c.type === "else") return this.labeled(c.startIndex, null, [], this.block(c));
          const body = c.childForFieldName("body");
          const labels = named(c).filter((x) => x.id !== body?.id);
          return this.labeled(c.startIndex, this.before(body, c.endIndex), labels, this.block(body));
        });
        return [this.stmt("decision", n, this.before(clauses[0], n.endIndex), [f("value")], branches)];
      }
      case "begin":
        return [this.rubyTry(n)];
      case "method":
      case "singleton_method":
        return [this.hidden(n, null, n)];
      case "class":
      case "module":
      case "singleton_class":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      default:
        return this.jump(n) ?? [this.action(n)];
    }
  }

  private rubyIf(n: Node): Stmt {
    const consequence = n.childForFieldName("consequence");
    const branches: Branch[] = [this.branch(consequence)];
    const alt = n.childForFieldName("alternative");
    if (alt?.type === "elsif") branches.push(this.nested(this.rubyIf(alt)));
    else if (alt) branches.push(this.branch(alt));
    return { ...this.stmt("decision", n, this.before(consequence, n.endIndex), [n.childForFieldName("condition")], branches), isIf: true };
  }

  /** begin ... rescue ... else ... ensure ... end, or a method body with rescue clauses. */
  private rubyTry(n: Node): Stmt {
    const kids = named(n);
    const body = kids.filter((c) => !RUBY_CLAUSE.test(c.type));
    const branches: Branch[] = [{ role: "controlled", stmts: body.flatMap((c) => this.statement(c)), params: [] }];
    for (const c of kids) {
      if (c.type === "rescue") branches.push(this.handler(c, named(c.childForFieldName("variable"))[0], c.childForFieldName("body")));
      else if (c.type === "else" || c.type === "ensure") branches.push(this.branch(c, "free"));
    }
    const first = body[0] ?? kids[0];
    return this.stmt("try", n, n.type === "begin" ? n.startIndex + 5 : (first?.startIndex ?? n.startIndex), [], branches);
  }

private swift(n: Node): Stmt[] {
    const f = (name: string) => n.childForFieldName(name);
    switch (n.type) {
      case "if_statement":
        return [this.swiftIf(n)];
      case "guard_statement": {
        // guard ... else { exit }: the else branch leaves, so the guard is an early return of the code after it
        const els = named(n).find((c) => c.type === "statements") ?? null;
        const conds = named(n).filter((c) => c.id !== els?.id);
        const end = this.text.lastIndexOf("else", els ? els.startIndex : n.endIndex);
        return [{ ...this.stmt("decision", n, end > n.startIndex ? end : n.endIndex, conds, [this.branch(els)], this.swiftBinds(n, { start: n.startIndex, end: n.endIndex })), isIf: true }];
      }
      case "for_statement": {
        const body = named(n).find((c) => c.type === "statements") ?? null;
        const end = this.before(body, n.endIndex) - 1;
        const span = { start: n.startIndex, end };
        const collection = f("collection");
        const writes = swiftNames(f("item")).map((id) => this.write(id, "loop", span, n.startIndex, [collection]));
        const where = named(n).find((c) => c.type === "where_clause") ?? null;
        return [this.stmt("loop", n, end, [collection, where], [this.branch(body)], writes)];
      }
      case "while_statement": {
        const body = named(n).find((c) => c.type === "statements") ?? null;
        const conds = named(n).filter((c) => c.id !== body?.id);
        const end = this.before(body, n.endIndex) - 1;
        return [this.stmt("loop", n, end, conds, [this.branch(body)], this.swiftBinds(n, { start: n.startIndex, end }))];
      }
      case "repeat_while_statement":
        return [this.stmt("loop", n, n.startIndex + 6, [f("condition")], [this.branch(named(n).find((c) => c.type === "statements"))])];
      case "switch_statement": {
        const entries = named(n).filter((c) => c.type === "switch_entry");
        const branches = entries.map((e) => {
          const labels = named(e).filter((c) => c.type === "switch_pattern" || c.type === "where_keyword" || c.type === "where_clause");
          const stmts = named(e).find((c) => c.type === "statements");
          const isDefault = named(e).some((c) => c.type === "default_keyword");
          const last = labels.at(-1);
          return this.labeled(e.startIndex, isDefault ? null : this.text.indexOf(":", last ? last.endIndex : e.startIndex) + 1, labels, this.block(stmts));
        });
        return [this.stmt("decision", n, this.before(entries[0], n.endIndex) - 1, [f("expr")], branches)];
      }
      case "do_statement": {
        const body = named(n).find((c) => c.type === "statements") ?? null;
        const branches: Branch[] = [this.branch(body)];
        for (const c of named(n).filter((x) => x.type === "catch_block")) {
          const err = c.childForFieldName("error");
          branches.push(this.handler(c, err?.childForFieldName("bound_identifier") ?? null, named(c).find((x) => x.type === "statements"), err));
        }
        return [this.stmt("try", n, n.startIndex + 2, [], branches)];
      }
      case "function_declaration":
      case "init_declaration":
        return [this.hidden(n, f("name"), n)];
      case "class_declaration":
      case "protocol_declaration":
      case "import_declaration":
      case "typealias_declaration":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      default:
        return this.jump(n) ?? [this.action(n)];
    }
  }

  /** if let x = y, guard let x = y, while let x = y: the names the conditions bind, from the value after each. */
  private swiftBinds(n: Node, span: Span): Write[] {
    return n.childrenForFieldName("bound_identifier").flatMap((b) => (b ? [this.write(b, "decl", span, b.startIndex, [b.nextNamedSibling])] : []));
  }

  private swiftIf(n: Node): Stmt {
    const { conds, consequence, alternative } = swiftIfParts(n);
    const branches: Branch[] = [this.branch(consequence)];
    if (alternative?.type === "if_statement") branches.push(this.nested(this.swiftIf(alternative)));
    else if (alternative) branches.push(this.branch(alternative));
    const end = conds.at(-1)?.endIndex ?? n.endIndex;
    return { ...this.stmt("decision", n, end, conds, branches, this.swiftBinds(n, { start: n.startIndex, end })), isIf: true };
  }

  private scala(n: Node): Stmt[] {
    const f = (name: string) => n.childForFieldName(name);
    switch (n.type) {
      case "if_expression":
        return [this.scalaIf(n)];
      case "match_expression": {
        const clauses = named(f("body")).filter((c) => c.type === "case_clause");
        const branches = clauses.map((c) => {
          const body = c.childrenForFieldName("body").filter((x): x is Node => x !== null);
          const labels = named(c).filter((x) => !body.some((b) => b.id === x.id));
          const arrow = this.text.indexOf("=>", labels.at(-1)?.endIndex ?? c.startIndex);
          const span = { start: c.startIndex, end: arrow + 2 };
          const params = scalaNames(c.childForFieldName("pattern"), true).map((id) => this.write(id, "decl", span, id.startIndex, [f("value")]));
          return { ...this.labeled(c.startIndex, arrow + 2, labels, body.flatMap((b) => this.statement(b))), params };
        });
        return [this.stmt("decision", n, this.before(f("body"), n.endIndex), [f("value")], branches)];
      }
      case "for_expression": {
        const body = f("body");
        const end = this.before(body, n.endIndex);
        const span = { start: n.startIndex, end };
        const enums = named(f("enumerators")).filter((e) => e.type === "enumerator");
        const writes = enums.filter(isGenerator).flatMap((e) => scalaNames(named(e)[0], false).map((id) => this.write(id, "loop", span, e.startIndex, [named(e)[1] ?? null])));
        return [this.stmt("loop", n, end, enums.flatMap((e) => named(e).slice(1)), [this.branch(body)], writes)];
      }
      case "while_expression": {
        const cond = f("condition");
        return [this.stmt("loop", n, cond ? cond.endIndex : n.endIndex, [cond], [this.branch(f("body"))])];
      }
      case "do_while_expression":
        return [this.stmt("loop", n, n.startIndex + 2, [f("condition")], [this.branch(f("body"))])];
      case "try_expression": {
        const body = f("body");
        const branches: Branch[] = [this.branch(body)];
        for (const c of named(n)) {
          if (c.type === "catch_clause") {
            for (const k of named(named(c).find((x) => x.type === "case_block")).filter((x) => x.type === "case_clause")) {
              const pattern = k.childForFieldName("pattern");
              const name = scalaNames(pattern, true)[0] ?? null;
              const stmts = k.childrenForFieldName("body").filter((x): x is Node => x !== null).flatMap((b) => this.statement(b));
              const span = pattern ? { start: pattern.startIndex, end: pattern.endIndex } : { start: k.startIndex, end: k.startIndex };
              branches.push({ role: "free", stmts, params: name ? [this.write(name, "decl", span, span.start, [])] : [] });
            }
          } else if (c.type === "finally_clause") branches.push(this.branch(named(c)[0], "free"));
        }
        return [this.stmt("try", n, n.startIndex + 3, [], branches)];
      }
      case "throw_expression":
        return [this.simple("throw", n)];
      case "function_definition":
        return [this.hidden(n, f("name"), n)];
      case "class_definition":
      case "object_definition":
      case "trait_definition":
      case "import_declaration":
      case "package_clause":
      case "type_definition":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      default:
        return this.jump(n) ?? [this.action(n)];
    }
  }

  private scalaIf(n: Node): Stmt {
    const cond = n.childForFieldName("condition");
    const alt = n.childForFieldName("alternative");
    const branches: Branch[] = [this.branch(n.childForFieldName("consequence"))];
    if (alt?.type === "if_expression") branches.push(this.nested(this.scalaIf(alt)));
    else if (alt) branches.push(this.branch(alt));
    return { ...this.stmt("decision", n, cond ? cond.endIndex : n.endIndex, [cond], branches), isIf: true };
  }

  private dart(n: Node): Stmt[] {
    const f = (name: string) => n.childForFieldName(name);
    switch (n.type) {
      case "if_statement":
        return [this.dartIf(n)];
      case "for_statement": {
        const parts = named(n).find((c) => c.type === "for_loop_parts") ?? null;
        const body = f("body");
        const end = this.before(body, n.endIndex);
        const name = parts?.childForFieldName("name") ?? null;
        if (name) {
          const values = parts!.childrenForFieldName("value").filter((x): x is Node => x !== null);
          return [this.stmt("loop", n, end, values, [this.branch(body)], [this.write(name, "loop", { start: n.startIndex, end }, n.startIndex, values)])];
        }
        const header = ["init", "condition", "update"].flatMap((x) => parts?.childrenForFieldName(x).filter((c): c is Node => c !== null) ?? []);
        return [this.stmt("loop", n, end, header, [this.branch(body)])];
      }
      case "while_statement": {
        const cond = f("condition");
        return [this.stmt("loop", n, cond ? cond.endIndex : n.endIndex, [cond], [this.branch(f("body"))])];
      }
      case "do_statement":
        return [this.stmt("loop", n, n.startIndex + 2, [f("condition")], [this.branch(f("body"))])];
      case "switch_statement": {
        const cases = named(f("body")).filter((c) => /^switch_statement_(case|default)$/.test(c.type));
        const branches = cases.map((c) => {
          const kids = named(c).filter((x) => x.type !== "case_builtin");
          const labels = kids.filter((x) => !DART_STATEMENT.test(x.type));
          const stmts = kids.filter((x) => DART_STATEMENT.test(x.type));
          const last = labels.at(-1);
          return this.labeled(c.startIndex, c.type === "switch_statement_default" ? null : this.text.indexOf(":", last ? last.endIndex : c.startIndex) + 1, labels, stmts.flatMap((s) => this.statement(s)));
        });
        const cond = f("condition");
        return [this.stmt("decision", n, cond ? cond.endIndex : n.endIndex, [cond], branches)];
      }
      case "try_statement": {
        const body = f("body");
        const branches: Branch[] = [this.branch(body)];
        let params: Node | null = null;
        for (const c of named(n)) {
          if (c.id === body?.id) continue;
          if (c.type === "catch_clause") params = named(c).find((x) => x.type === "catch_parameters") ?? null;
          else if (c.type === "block") {
            branches.push(this.handler(c, named(params)[0] ?? null, c, params));
            params = null;
          } else if (c.type === "finally_clause") branches.push(this.branch(named(c)[0], "free"));
        }
        return [this.stmt("try", n, n.startIndex + 3, [], branches)];
      }
      case "expression_statement": {
        const inner = named(n)[0];
        if (inner?.type === "throw_expression" || inner?.type === "rethrow_expression") return [this.simple("throw", n)];
        return [this.action(n)];
      }
      case "local_function_declaration": {
        const fn = named(n)[0] ?? null;
        return [this.hidden(n, fn?.childForFieldName("parameters")?.childForFieldName("name") ?? null, fn)];
      }
      case "function_signature":
      case "method_signature":
        return [this.hidden(n, (n.type === "method_signature" ? named(n)[0] : n)?.childForFieldName("name") ?? null, n)];
      case "function_body":
      case "class_definition":
      case "mixin_declaration":
      case "extension_declaration":
      case "enum_declaration":
      case "import_or_export":
      case "library_name":
      case "part_directive":
      case "part_of_directive":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      default:
        return this.jump(n) ?? [this.action(n)];
    }
  }

  private dartIf(n: Node): Stmt {
    const consequence = n.childForFieldName("consequence");
    const alt = n.childForFieldName("alternative");
    const conds = named(n).filter((c) => consequence !== null && c.endIndex <= consequence.startIndex);
    const branches: Branch[] = [this.branch(consequence)];
    if (alt?.type === "if_statement") branches.push(this.nested(this.dartIf(alt)));
    else if (alt) branches.push(this.branch(alt));
    const close = consequence ? this.text.lastIndexOf(")", consequence.startIndex) : -1;
    return { ...this.stmt("decision", n, close > n.startIndex ? close + 1 : n.endIndex, conds, branches), isIf: true };
  }

  private c(n: Node): Stmt[] {
    const f = (name: string) => n.childForFieldName(name);
    switch (n.type) {
      case "if_statement":
        return [this.cIf(n)];
      case "for_statement": {
        const body = f("body");
        const header = ["initializer", "condition", "update"].flatMap((x) => n.childrenForFieldName(x).filter((c): c is Node => c !== null));
        return [this.stmt("loop", n, this.before(body, n.endIndex), header, [this.branch(body)])];
      }
      case "for_range_loop": {
        const body = f("body");
        const end = this.before(body, n.endIndex);
        const right = f("right");
        const writes = cNames(f("declarator")).map((id) => this.write(id, "loop", { start: n.startIndex, end }, n.startIndex, [right]));
        return [this.stmt("loop", n, end, [right], [this.branch(body)], writes)];
      }
      case "while_statement": {
        const cond = f("condition");
        return [this.stmt("loop", n, cond ? cond.endIndex : n.endIndex, [cond], [this.branch(f("body"))])];
      }
      case "do_statement":
        return [this.stmt("loop", n, n.startIndex + 2, [f("condition")], [this.branch(f("body"))])];
      case "switch_statement": {
        const cases = named(f("body")).filter((c) => c.type === "case_statement");
        const branches = cases.map((c) => {
          const value = c.childForFieldName("value");
          const stmts = named(c).filter((x) => x.id !== value?.id);
          return this.labeled(c.startIndex, value ? this.text.indexOf(":", value.endIndex) + 1 : null, value ? [value] : [], stmts.flatMap((s) => this.statement(s)));
        });
        const cond = f("condition");
        return [this.stmt("decision", n, cond ? cond.endIndex : n.endIndex, [cond], branches)];
      }
      case "try_statement": {
        const body = f("body");
        const branches: Branch[] = [this.branch(body)];
        for (const c of named(n).filter((x) => x.type === "catch_clause")) {
          const param = named(c.childForFieldName("parameters"))[0];
          branches.push(this.handler(c, cName(param?.childForFieldName("declarator")), c.childForFieldName("body"), param));
        }
        return [this.stmt("try", n, n.startIndex + 3, [], branches)];
      }
      case "labeled_statement": {
        const inner = named(n).filter((c) => c.type !== "statement_identifier").pop();
        return inner ? this.statement(inner) : [];
      }
      case "goto_statement":
        return [this.simple("jump", n, null)];
      case "expression_statement": {
        const inner = named(n)[0];
        if (inner?.type === "throw_expression") return [this.simple("throw", n)];
        return [this.action(n)];
      }
      case "function_definition":
        return [this.hidden(n, cName(f("declarator")), n)];
      case "class_specifier":
      case "struct_specifier":
      case "union_specifier":
      case "enum_specifier":
      case "namespace_definition":
      case "template_declaration":
      case "using_declaration":
      case "alias_declaration":
      case "type_definition":
      case "preproc_include":
      case "preproc_def":
      case "preproc_function_def":
      case "empty_statement":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      default:
        return this.jump(n) ?? [this.action(n)];
    }
  }

  private cIf(n: Node): Stmt {
    const cond = n.childForFieldName("condition");
    const alt = named(n.childForFieldName("alternative"))[0];
    const branches: Branch[] = [this.branch(n.childForFieldName("consequence"))];
    if (alt?.type === "if_statement") branches.push(this.nested(this.cIf(alt)));
    else if (alt) branches.push(this.branch(alt));
    return { ...this.stmt("decision", n, cond ? cond.endIndex : n.endIndex, [cond], branches), isIf: true };
  }

  private php(n: Node): Stmt[] {
    const f = (name: string) => n.childForFieldName(name);
    switch (n.type) {
      case "if_statement":
      case "else_if_clause":
        return [this.phpIf(n, n.type === "if_statement" ? n.childrenForFieldName("alternative").filter((c): c is Node => c !== null) : [])];
      case "switch_statement": {
        const cases = named(f("body")).filter((c) => c.type === "case_statement" || c.type === "default_statement");
        const branches = cases.map((c) => {
          const value = c.childForFieldName("value");
          const stmts = named(c).filter((x) => x.id !== value?.id);
          return this.labeled(c.startIndex, value ? this.text.indexOf(":", value.endIndex) + 1 : null, value ? [value] : [], stmts.flatMap((s) => this.statement(s)));
        });
        return [this.stmt("decision", n, this.before(cases[0], n.endIndex), [f("condition")], branches)];
      }
      case "for_statement": {
        const body = f("body");
        const header = ["initialize", "condition", "update", "increment"].flatMap((x) => n.childrenForFieldName(x).filter((c): c is Node => c !== null));
        return [this.stmt("loop", n, this.before(body, n.endIndex), header, [this.branch(body)])];
      }
      case "foreach_statement": {
        const body = f("body");
        const end = this.before(body, n.endIndex);
        const [iterated, ...targets] = named(n).filter((c) => c.id !== body?.id);
        const writes = targets.flatMap((t) => this.loopWrites(t, iterated ?? null, { start: n.startIndex, end }));
        return [this.stmt("loop", n, end, [iterated], [this.branch(body)], writes)];
      }
      case "while_statement": {
        const body = f("body");
        return [this.stmt("loop", n, this.before(body, n.endIndex), [f("condition")], [this.branch(body)])];
      }
      case "do_statement":
        return [this.stmt("loop", n, n.startIndex + 2, [f("condition")], [this.branch(f("body"))])];
      case "try_statement": {
        const body = f("body");
        const branches: Branch[] = [this.branch(body)];
        for (const c of named(n)) {
          if (c.type === "catch_clause") branches.push(this.handler(c, c.childForFieldName("name"), c.childForFieldName("body")));
          else if (c.type === "finally_clause") branches.push(this.branch(c.childForFieldName("body"), "free"));
        }
        return [this.stmt("try", n, body ? body.startIndex + 1 : n.endIndex, [], branches)];
      }
      case "expression_statement": {
        const inner = named(n)[0];
        if (inner?.type === "throw_expression") return [this.simple("throw", n)];
        return [this.action(n)];
      }
      case "function_definition":
        return [this.hidden(n, null, n)];
      case "class_declaration":
      case "interface_declaration":
      case "trait_declaration":
      case "enum_declaration":
      case "namespace_definition":
      case "namespace_use_declaration":
      case "php_tag":
      case "text_interpolation":
      case "global_declaration":
      case "const_declaration":
      case "declare_statement":
      case "empty_statement":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      default:
        return this.jump(n) ?? [this.action(n)];
    }
  }

  private phpIf(n: Node, alts: Node[]): Stmt {
    const body = n.childForFieldName("body");
    const branches: Branch[] = [this.branch(body)];
    const [first, ...rest] = alts;
    if (first?.type === "else_clause") branches.push(this.branch(first.childForFieldName("body")));
    else if (first?.type === "else_if_clause") branches.push(this.nested(this.phpIf(first, rest)));
    return { ...this.stmt("decision", n, this.before(body, n.endIndex), [n.childForFieldName("condition")], branches), isIf: true };
  }

  unit(): Unit {
    const n = this.root;
    const v = this.v;
    if (v.functions.has(n.type) || v.lambdas.has(n.type)) {
      const params = parameterNodes(this.lang, n).map((p) => this.write(p.name, "param", { start: p.node.startIndex, end: p.node.endIndex }, p.node.startIndex, [p.value]));
      // the entry ends before the body's brace (a Kotlin function_body, a C# =>)
      const anchor = n.childForFieldName("body") ?? named(n).find((c) => c.type === "function_body" || c.type === "statements") ?? bodyOf(this.lang, n);
      return { text: this.text, entry: { start: n.startIndex, end: this.before(anchor, n.endIndex) }, params, body: this.body(n) };
    }
    if (v.classes.has(n.type) || v.fields.has(n.type)) return { text: this.text, entry: null, params: [], body: [this.stmt("action", n, n.endIndex, [n], [])] };
    return { text: this.text, entry: null, params: [], body: named(n).flatMap((c) => this.statement(c)) };
  }
}

/** The function, lambda or class node a symbol was extracted from (the outermost starting at its range), or the file for module symbols. */
export function definitionNode(lang: StatementLanguage, root: Node, symbol: SymbolFact): Node {
  if (symbol.kind === "module") return root;
  const v = VOCAB[lang];
  const row = symbol.range.startLine - 1;
  const column = symbol.range.startCol - 1;
  // descend by hand: a zero-width token at the point (Scala's automatic semicolons) hides the definition from descendantForPosition
  let deepest = root;
  for (let next: Node | undefined = deepest; next; ) {
    deepest = next;
    next = named(deepest).find((c) => {
      const s = c.startPosition;
      const e = c.endPosition;
      return (s.row < row || (s.row === row && s.column <= column)) && (e.row > row || (e.row === row && e.column > column));
    });
  }
  let node: Node | null = null;
  for (let n: Node | null = deepest; n; n = n.parent) {
    if (n.startPosition.row !== row || n.startPosition.column !== column) {
      if (node) break;
      continue;
    }
    if (v.functions.has(n.type) || v.lambdas.has(n.type) || v.classes.has(n.type) || (symbol.kind === "field" && v.fields.has(n.type))) node = n;
  }
  if (!node) throw new Error(`no declaration for ${symbol.id} at ${symbol.file}:${symbol.range.startLine}:${symbol.range.startCol}; re-run skim index`);
  return node;
}

/** The statement unit of a symbol of a tree-sitter statement language. */
export function syntaxUnit(lang: StatementLanguage, root: Node, text: string, symbol: SymbolFact): Unit {
  return new Builder(lang, text, definitionNode(lang, root, symbol)).unit();
}
