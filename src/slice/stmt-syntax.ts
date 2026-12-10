import type { Node } from "@vscode/tree-sitter-wasm";
import type { SymbolFact } from "../model.ts";
import type { Branch, Call, Header, Ref, Span, Stmt, StmtKind, Unit, Write } from "./stmt.ts";
import { callParts, fieldNodes, named, parameterNodes, rootName, VOCAB, type StatementLanguage, type Vocab } from "./syntax-lang.ts";

/**
 * Tree-sitter adapter of the statement core for Python, Go and Java: statements by node type, and variables keyed
 * by the scope that binds them (the enclosing function in Python, the enclosing block in Go and Java).
 */

/** Containers whose identifiers are all bound by an assignment: a, b = ...; (x, y) in ...; x, err := ... */
const PATTERN = /^(pattern_list|tuple_pattern|list_pattern|tuple|list|expression_list|as_pattern_target|list_splat_pattern|parenthesized_expression)$/;
/** Member accesses through which a write reaches its object. */
const ACCESS = /^(attribute|selector_expression|field_access)$/;

function flat(text: string, max: number): string {
  const t = text.replace(/\s+/g, " ").trim();
  return t.length > max ? `${t.slice(0, max - 3)}...` : t;
}

interface Binding {
  name: string;
  start: number;
}

/**
 * Variables of one function, lambda or file, keyed by the scope that binds them: the enclosing function in Python
 * (global and nonlocal names are outside), the enclosing block in Go and Java (the latest binding before the use).
 */
export class Bindings {
  private readonly v: Vocab;
  /** Scope node id -> bindings it holds. */
  private readonly bindings = new Map<number, Binding[]>();
  /** Identifiers that declare a variable (not reads). */
  private readonly declaring = new Set<number>();
  /** Python: names a function declares global or nonlocal, by function node id. */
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

  /** The scope a binding at n belongs to: the nearest scope above it, within the unit. */
  private scopeAbove(n: Node): Node {
    for (let p = n.parent; p; p = p.parent) if (this.isScope(p)) return p;
    return this.root;
  }

  private bind(id: Node, scope: Node): void {
    if (id.type !== "identifier") return;
    this.declaring.add(id.id);
    const list = this.bindings.get(scope.id);
    const b = { name: id.text, start: id.startIndex };
    if (list) list.push(b);
    else this.bindings.set(scope.id, [b]);
  }

  /** Identifiers a binding target names: a, (b, c), *d. */
  patternIds(n: Node | null): Node[] {
    if (!n) return [];
    if (n.type === "identifier") return [n];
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
      if (n.type === "global_statement" || n.type === "nonlocal_statement") {
        const fn = this.scopeAbove(n);
        const set = this.outer.get(fn.id) ?? new Set<string>();
        for (const id of named(n)) set.add(id.text);
        this.outer.set(fn.id, set);
      }
      for (const [type, field] of this.v.binds) {
        if (n.type !== type) continue;
        for (const target of fieldNodes(n, field)) for (const id of this.patternIds(target)) this.bind(id, this.scopeAbove(id));
      }
      for (const c of named(n)) visit(c);
    };
    visit(top);
  }

  /** True when the identifier declares a variable instead of reading one. */
  declares(id: Node): boolean {
    return this.declaring.has(id.id);
  }

  /** Key of the binding an identifier refers to; null when it is bound outside the unit. */
  key(id: Node): string | null {
    const name = id.text;
    const pos = id.startIndex;
    for (let a: Node | null = id; a; a = a.parent) {
      if (!this.isScope(a)) continue;
      if (this.lang === "python" && this.outer.get(a.id)?.has(name)) return null;
      const list = (this.bindings.get(a.id) ?? []).filter((b) => b.name === name);
      if (this.lang === "python") {
        if (list.length > 0) return `${name}@${a.startIndex}`;
      } else {
        let best: Binding | undefined;
        for (const b of list) if (b.start <= pos && (!best || b.start > best.start)) best = b;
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
    const p = id.parent;
    if (!p) return true;
    for (const [type, field] of this.v.notRead) if (p.type === type && fieldNodes(p, field).some((c) => c.id === id.id)) return false;
    return true;
  }

  /** "request.args" for request.args.get(...), "r.URL" for r.URL.Query(): access chains up to a called member. */
  private access(id: Node): string {
    let n = id;
    for (let p = n.parent; p && ACCESS.test(p.type) && p.childForFieldName(this.v.members[p.type]!)?.id === n.id; p = n.parent) {
      const gp = p.parent;
      if (gp && this.v.calls[gp.type] && (gp.childForFieldName(this.v.calls[gp.type]!.callee)?.id === p.id || gp.childForFieldName("object")?.id === p.id)) break;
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
      if (n.type === "identifier") {
        if (this.isRead(n)) out.push(this.ref(n));
        return;
      }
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
    if (n.type === "identifier") return [n];
    if (PATTERN.test(n.type)) return named(n).flatMap((c) => this.targets(c));
    const root = rootName(this.lang, n);
    return root ? [root] : [];
  }

  private calleeText(call: Node): string {
    if (call.type === "method_invocation") {
      const obj = call.childForFieldName("object");
      return flat(`${obj ? `${obj.text}.` : ""}${call.childForFieldName("name")?.text ?? ""}`, 60);
    }
    if (call.type === "object_creation_expression") return flat(`new ${call.childForFieldName("type")?.text ?? ""}`, 60);
    return flat(call.childForFieldName(this.v.calls[call.type]!.callee)?.text ?? "", 60);
  }

  closure(fn: Node, controls: Header[] = []): Branch {
    const params = parameterNodes(this.lang, fn).map((p) => ({ ...this.write(p.name, "param", { start: p.node.startIndex, end: p.node.endIndex }, p.node.startIndex, [p.value]), controls }));
    const body = fn.childForFieldName("body");
    let stmts: Stmt[] = [];
    if (body) stmts = this.isBlock(body) ? this.block(body) : [this.simple("return", body)];
    return { role: "closure", stmts, params, controls };
  }

  private collect(node: Node, span: Span, out: { writes: Write[]; calls: Call[]; closures: Branch[] }): void {
    const v = this.v;
    const visit = (n: Node, controls: Header[]): void => {
      if (n.id !== node.id && (v.functions.has(n.type) || v.lambdas.has(n.type))) {
        out.closures.push(this.closure(n, controls));
        return;
      }
      if (v.skip.has(n.type) && n.id !== node.id) return;
      const assign = v.assigns[n.type];
      if (assign) {
        for (const left of fieldNodes(n, assign.left)) for (const id of this.targets(left)) out.writes.push({ ...this.write(id, "assign", span, n.startIndex, [n]), controls });
      } else if (v.updates.has(n.type)) {
        for (const id of this.targets(named(n)[0] ?? null)) out.writes.push({ ...this.write(id, "assign", span, n.startIndex, [n]), controls });
      }
      if (v.calls[n.type]) {
        const parts = callParts(this.lang, n);
        if (parts.receiver && v.mutating.test(parts.member)) {
          const root = rootName(this.lang, parts.receiver);
          if (root) out.writes.push({ ...this.write(root, "assign", span, n.startIndex, [n]), controls });
        }
        out.calls.push({
          start: n.startIndex,
          end: n.endIndex,
          col: n.startPosition.column + 1,
          text: n.text,
          callee: this.calleeText(n),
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
  private before(body: Node | null, fallback: number): number {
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

  private isBlock(n: Node): boolean {
    return n.type === "block" || n.type === "statement_list" || n.type === "constructor_body";
  }

  /** Statements of a block, or of a single statement used as a body. */
  block(n: Node | null): Stmt[] {
    if (!n) return [];
    if (!this.isBlock(n)) return this.statement(n);
    return named(n).flatMap((c) => this.statement(c));
  }

  private branch(n: Node | null, role: Branch["role"] = "controlled", params: Write[] = []): Branch {
    return { role, stmts: this.block(n), params };
  }

  private exitsCall(n: Node): boolean {
    const call = named(n)[0];
    return call !== undefined && this.v.calls[call.type] !== undefined && this.v.exits.test(callParts(this.lang, call).chain);
  }

  private hidden(n: Node, nameField: string | null, closure: Node | null): Stmt {
    const name = nameField ? n.childForFieldName(nameField) : null;
    const span = { start: n.startIndex, end: n.endIndex };
    const writes = name && name.type === "identifier" ? [this.write(name, "decl", span, n.startIndex, [])] : [];
    const st = this.stmt("hidden", n, n.endIndex, closure ? [] : [n], closure ? [this.closure(closure)] : [], writes);
    return st;
  }

  statement(n: Node): Stmt[] {
    if (this.isBlock(n)) return this.block(n);
    switch (this.lang) {
      case "python":
        return this.python(n);
      case "go":
        return this.go(n);
      case "java":
        return this.java(n);
    }
  }

  private loopWrites(targets: Node | null, value: Node | null, span: Span): Write[] {
    return this.scopes.patternIds(targets).map((id) => this.write(id, "loop", span, span.start, [value]));
  }

  private python(n: Node): Stmt[] {
    const f = (name: string) => n.childForFieldName(name);
    switch (n.type) {
      case "if_statement":
      case "elif_clause": {
        const consequence = f("consequence");
        const alts = n.type === "if_statement" ? fieldNodes(n, "alternative") : [];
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
          if (c.type === "except_clause" || c.type === "except_group_clause") {
            const alias = c.descendantsOfType("as_pattern_target")[0] ?? null;
            const span = alias ? { start: alias.startIndex, end: alias.endIndex } : { start: c.startIndex, end: c.startIndex };
            const params = this.scopes.patternIds(alias).map((id) => this.write(id, "decl", span, span.start, []));
            branches.push(this.branch(named(c).find((x) => x.type === "block") ?? null, "free", params));
          } else if (c.type === "else_clause") branches.push(this.branch(c.childForFieldName("body"), "free"));
          else if (c.type === "finally_clause") branches.push(this.branch(named(c).find((x) => x.type === "block") ?? null, "free"));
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
        const branches = named(body).filter((c) => c.type === "case_clause").map((c): Branch => {
          const consequence = c.childForFieldName("consequence");
          const end = this.before(consequence, c.endIndex);
          const reads = named(c).filter((x) => x.type !== "block").flatMap((x) => this.reads(x));
          return { role: "controlled", stmts: this.block(consequence), params: [], label: { start: c.startIndex, end, reads } };
        });
        return [this.stmt("decision", n, this.before(body, n.endIndex), [f("subject")], branches)];
      }
      case "return_statement":
        return [this.simple("return", n)];
      case "raise_statement":
        return [this.simple("throw", n)];
      case "break_statement":
      case "continue_statement":
        return [this.simple("jump", n, null)];
      case "function_definition":
        return [this.hidden(n, "name", n)];
      case "class_definition":
        return [this.hidden(n, "name", null)];
      case "decorated_definition": {
        const def = f("definition");
        if (!def) return [];
        const st = def.type === "function_definition" ? this.hidden(def, "name", def) : this.hidden(def, "name", null);
        return [{ ...st, start: n.startIndex }];
      }
      case "pass_statement":
      case "import_statement":
      case "import_from_statement":
      case "future_import_statement":
      case "global_statement":
      case "nonlocal_statement":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      case "expression_statement":
        return [this.simple(this.exitsCall(n) ? "throw" : "action", n)];
      default:
        return [this.simple("action", n)];
    }
  }

  private pyIf(n: Node, consequence: Node | null, alts: Node[]): Stmt {
    const branches: Branch[] = [this.branch(consequence)];
    const [first, ...rest] = alts;
    if (first?.type === "else_clause") branches.push(this.branch(first.childForFieldName("body")));
    else if (first?.type === "elif_clause") branches.push({ role: "controlled", stmts: [this.pyIf(first, first.childForFieldName("consequence"), rest)], params: [] });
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
        const branches = cases.map((c): Branch => {
          const labels = [...fieldNodes(c, "value"), ...fieldNodes(c, "type"), ...fieldNodes(c, "communication")];
          const stmts = named(c).filter((x) => !labels.some((l) => l.id === x.id));
          const end = labels.length > 0 ? labels[labels.length - 1]!.endIndex + 1 : c.startIndex + c.text.indexOf(":") + 1;
          const label = c.type === "default_case" ? {} : { label: { start: c.startIndex, end, reads: labels.flatMap((l) => this.reads(l)) } };
          return { role: "controlled", stmts: stmts.flatMap((s) => this.statement(s)), params: [], ...label };
        });
        const end = cases[0] ? this.text.lastIndexOf("{", cases[0].startIndex) : n.endIndex;
        return [this.stmt("decision", n, this.before(cases[0] ?? null, end), header, branches)];
      }
      case "return_statement":
        return [this.simple("return", n)];
      case "break_statement":
      case "continue_statement":
      case "goto_statement":
      case "fallthrough_statement":
        return [this.simple("jump", n, null)];
      case "labeled_statement": {
        const inner = named(n).filter((c) => c.type !== "label_name").pop();
        return inner ? this.statement(inner) : [];
      }
      case "expression_statement":
        return [this.simple(this.exitsCall(n) ? "throw" : "action", n)];
      case "type_declaration":
      case "empty_statement":
        return [this.stmt("hidden", n, n.endIndex, [], [])];
      default:
        return [this.simple("action", n)];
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
        const header = [...fieldNodes(n, "init"), f("condition"), ...fieldNodes(n, "update")];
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
            const name = p?.childForFieldName("name");
            const params = name && p ? [this.write(name, "decl", { start: p.startIndex, end: p.endIndex }, p.startIndex, [])] : [];
            branches.push(this.branch(c.childForFieldName("body"), "free", params));
          } else if (c.type === "finally_clause") branches.push(this.branch(named(c).find((x) => x.type === "block") ?? null, "free"));
        }
        return [this.stmt("try", n, body ? body.startIndex + 1 : n.endIndex, [f("resources")], branches)];
      }
      case "switch_expression":
      case "switch_statement": {
        const body = f("body");
        const cond = f("condition");
        const branches = named(body).map((g): Branch => {
          const labels = named(g).filter((x) => x.type === "switch_label");
          const rest = named(g).filter((x) => x.type !== "switch_label");
          const last = labels[labels.length - 1];
          const isDefault = labels.length === 1 && labels[0]!.text === "default";
          const label = !last || isDefault ? {} : { label: { start: g.startIndex, end: last.endIndex + 1, reads: labels.flatMap((l) => this.reads(l)) } };
          return { role: "controlled", stmts: rest.flatMap((s) => this.statement(s)), params: [], ...label };
        });
        return [this.stmt("decision", n, cond ? cond.endIndex : n.endIndex, [cond], branches)];
      }
      case "expression_statement": {
        const inner = named(n)[0];
        if (inner && (inner.type === "switch_expression")) return this.statement(inner);
        return [this.simple("action", n)];
      }
      case "return_statement":
      case "yield_statement":
        return [this.simple("return", n)];
      case "throw_statement":
        return [this.simple("throw", n)];
      case "break_statement":
      case "continue_statement":
        return [this.simple("jump", n, null)];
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
        return [this.simple("action", n)];
    }
  }

  unit(): Unit {
    const n = this.root;
    const v = this.v;
    if (v.functions.has(n.type) || v.lambdas.has(n.type)) {
      const body = n.childForFieldName("body");
      const params = parameterNodes(this.lang, n).map((p) => this.write(p.name, "param", { start: p.node.startIndex, end: p.node.endIndex }, p.node.startIndex, [p.value]));
      const stmts = !body ? [] : this.isBlock(body) ? this.block(body) : [this.simple("return", body)];
      return { text: this.text, entry: { start: n.startIndex, end: this.before(body, n.endIndex) }, params, body: stmts };
    }
    if (v.classes.has(n.type) || n.type === "field_declaration") return { text: this.text, entry: null, params: [], body: [this.stmt("action", n, n.endIndex, [n], [])] };
    return { text: this.text, entry: null, params: [], body: named(n).flatMap((c) => this.statement(c)) };
  }
}

/** The function, lambda or class node a symbol was extracted from (the outermost starting at its range), or the file for module symbols. */
export function definitionNode(lang: StatementLanguage, root: Node, symbol: SymbolFact): Node {
  if (symbol.kind === "module") return root;
  const v = VOCAB[lang];
  let node: Node | null = null;
  for (let n: Node | null = root.descendantForPosition({ row: symbol.range.startLine - 1, column: symbol.range.startCol - 1 }); n; n = n.parent) {
    if (n.startPosition.row !== symbol.range.startLine - 1 || n.startPosition.column !== symbol.range.startCol - 1) {
      if (node) break;
      continue;
    }
    if (v.functions.has(n.type) || v.lambdas.has(n.type) || v.classes.has(n.type) || (symbol.kind === "field" && n.type === "field_declaration")) node = n;
  }
  if (!node) throw new Error(`no declaration for ${symbol.id} at ${symbol.file}:${symbol.range.startLine}:${symbol.range.startCol}; re-run skim index`);
  return node;
}

/** The statement unit of a Python, Go or Java symbol. */
export function syntaxUnit(lang: StatementLanguage, root: Node, text: string, symbol: SymbolFact): Unit {
  return new Builder(lang, text, definitionNode(lang, root, symbol)).unit();
}
