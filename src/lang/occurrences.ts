import type { Node } from "@vscode/tree-sitter-wasm";
import type { Range } from "../model.ts";
import type { SyntaxLanguage } from "./registry.ts";
import { exprOf, typeRef, type Expr, type TypeRef } from "./scope.ts";

/**
 * Name occurrences of a tree-sitter file kept after the tree is freed, for reference facts: bare names, member
 * accesses, type names and imported names. Calls are not occurrences (the call resolver covers them), and
 * neither are the names a declaration introduces.
 */
export type Occurrence =
  | { k: "name"; name: string; pos: number; range: Range; write: boolean }
  | { k: "member"; recv: Expr; name: string; pos: number; range: Range; write: boolean }
  | { k: "type"; type: TypeRef; pos: number; range: Range }
  | { k: "import"; local: string; pos: number; range: Range };

/** Languages with reference facts beyond calls. */
export const REF_LANGUAGES: ReadonlySet<SyntaxLanguage> = new Set(["python", "go", "java"]);

/** A field declaration: its name and the node that declares it. */
export interface FieldDecl {
  name: Node;
  decl: Node;
}

function rangeOf(n: Node): Range {
  return { startLine: n.startPosition.row + 1, startCol: n.startPosition.column + 1, endLine: n.endPosition.row + 1, endCol: n.endPosition.column + 1 };
}

const named = (n: Node | null | undefined): Node[] => (n ? n.namedChildren.filter((c): c is Node => c !== null && !/comment/.test(c.type)) : []);
const is = (a: Node | null | undefined, b: Node) => a !== null && a !== undefined && a.startIndex === b.startIndex && a.endIndex === b.endIndex && a.type === b.type;

const MEMBER: Partial<Record<SyntaxLanguage, Record<string, [string, string]>>> = {
  python: { attribute: ["object", "attribute"] },
  go: { selector_expression: ["operand", "field"] },
  java: { field_access: ["object", "field"] },
};

/** The called name of a call node: its identifier is a call site, not an occurrence. */
function calleeName(lang: SyntaxLanguage, n: Node): Node | null {
  const fn =
    lang === "java"
      ? n.type === "method_invocation" ? n.childForFieldName("name") : n.type === "object_creation_expression" ? n.childForFieldName("type") : null
      : (lang === "python" && n.type === "call") || (lang === "go" && n.type === "call_expression") ? n.childForFieldName("function") : null;
  if (!fn) return null;
  const member = MEMBER[lang]?.[fn.type];
  return member ? fn.childForFieldName(member[1]) : fn;
}

const ASSIGN_LEFT: Record<string, string> = {
  assignment: "left",
  augmented_assignment: "left",
  assignment_statement: "left",
  assignment_expression: "left",
};
const UPDATES = new Set(["update_expression", "inc_statement", "dec_statement"]);

function isWrite(n: Node): boolean {
  let c = n;
  let p = n.parent;
  while (p && /^(expression_list|pattern_list|tuple_pattern|list_pattern|parenthesized_expression)$/.test(p.type)) {
    c = p;
    p = p.parent;
  }
  if (!p) return false;
  const left = ASSIGN_LEFT[p.type];
  if (left) return is(p.childForFieldName(left), c);
  return UPDATES.has(p.type);
}

/** True for a name a declaration introduces (the name field of its parent), parameters and keyword names. */
function declares(n: Node): boolean {
  const p = n.parent;
  if (!p) return false;
  if (is(p.childForFieldName("name"), n)) return true;
  if (/^(parameters|lambda_parameters|global_statement|nonlocal_statement|typed_parameter|list_splat_pattern|dictionary_splat_pattern)$/.test(p.type)) return true;
  return false;
}

const TYPE_NODES = new Set(["type_identifier", "scoped_type_identifier", "qualified_type"]);

export function collectOccurrences(lang: SyntaxLanguage, root: Node, selfNames: readonly string[]): Occurrence[] {
  if (!REF_LANGUAGES.has(lang)) return [];
  const out: Occurrence[] = [];
  const member = MEMBER[lang] ?? {};
  const visit = (n: Node, inType: boolean): void => {
    if (/comment|string/.test(n.type)) return;
    if (n.type === "import_declaration" && lang === "java") {
      const path = named(n).find((c) => c.type === "scoped_identifier" || c.type === "identifier");
      const last = path?.type === "scoped_identifier" ? path.childForFieldName("name") : path;
      if (last && !n.children.some((c) => c?.type === "asterisk")) out.push({ k: "import", local: last.text, pos: last.startIndex, range: rangeOf(last) });
      return;
    }
    if (n.type === "import_from_statement" && lang === "python") {
      for (const item of n.childrenForFieldName("name")) {
        if (!item) continue;
        const name = item.type === "aliased_import" ? item.childForFieldName("name") : item;
        const local = item.type === "aliased_import" ? item.childForFieldName("alias")?.text : item.text;
        if (name && local) out.push({ k: "import", local, pos: name.startIndex, range: rangeOf(name) });
      }
      return;
    }
    if (n.type === "import_statement" || n.type === "import_declaration" || n.type === "package_clause" || n.type === "package_declaration") return;
    if (TYPE_NODES.has(n.type) && !declares(n)) {
      const t = typeRef(n);
      const name = n.type === "type_identifier" ? n : (n.childForFieldName("name") ?? n);
      if (t) out.push({ k: "type", type: t, pos: n.startIndex, range: rangeOf(name) });
      return;
    }
    if (lang === "python" && n.type === "type") {
      for (const c of named(n)) visit(c, true);
      return;
    }
    const callee = calleeName(lang, n);
    const m = member[n.type];
    if (m) {
      const of = n.childForFieldName(m[0]);
      const name = n.childForFieldName(m[1]);
      const recv = exprOf(lang, of, selfNames);
      if (name && recv) {
        if (inType) {
          const t = typeRef(n);
          if (t) out.push({ k: "type", type: t, pos: n.startIndex, range: rangeOf(name) });
        } else out.push({ k: "member", recv, name: name.text, pos: n.startIndex, range: rangeOf(name), write: isWrite(n) });
      }
      if (of) visit(of, inType);
      return;
    }
    if (n.type === "identifier" && !declares(n) && !selfNames.includes(n.text)) {
      if (inType) out.push({ k: "type", type: { name: n.text, qualifier: null }, pos: n.startIndex, range: rangeOf(n) });
      else out.push({ k: "name", name: n.text, pos: n.startIndex, range: rangeOf(n), write: isWrite(n) });
      return;
    }
    for (const c of named(n)) {
      if (callee && is(callee, c)) continue;
      if (callee && member[c.type] && is(c.childForFieldName(member[c.type]![1]), callee)) {
        // a member call: the receiver is an occurrence, the called name is not
        const of = c.childForFieldName(member[c.type]![0]);
        if (of) visit(of, inType);
        continue;
      }
      visit(c, inType);
    }
  };
  visit(root, false);
  return out;
}

/** Field declarations of Java classes and Go structs, with the node that declares each name. */
export function fieldDecls(lang: SyntaxLanguage, root: Node): FieldDecl[] {
  const out: FieldDecl[] = [];
  const visit = (n: Node): void => {
    if (n.type === "field_declaration") {
      if (lang === "java" && n.parent?.type === "class_body") {
        for (const d of n.childrenForFieldName("declarator")) {
          const name = d?.childForFieldName("name");
          if (name) out.push({ name, decl: n });
        }
      } else if (lang === "go" && n.parent?.parent?.type === "struct_type") {
        for (const name of n.childrenForFieldName("name")) if (name) out.push({ name, decl: n });
      }
    }
    for (const c of named(n)) visit(c);
  };
  visit(root);
  return out;
}
