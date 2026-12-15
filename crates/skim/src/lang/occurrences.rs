//! Name occurrences of a tree-sitter file kept after the tree is freed, for reference facts (src/lang/occurrences.ts):
//! bare names, member accesses, type names and imported names. Calls are not occurrences (the call resolver covers
//! them), and neither are the names a declaration introduces.

use std::collections::HashSet;

use super::scope::{Expr, TypeRef, expr_of, field, named, type_ref};
use super::tree::Node;
use crate::js;
use crate::model::Range;
use crate::re;

#[derive(Clone, Debug, PartialEq)]
pub enum Occurrence {
    Name {
        name: String,
        pos: usize,
        range: Range,
        write: bool,
    },
    Member {
        recv: Expr,
        name: String,
        pos: usize,
        range: Range,
        write: bool,
    },
    Type {
        ty: TypeRef,
        pos: usize,
        range: Range,
    },
    Import {
        local: String,
        pos: usize,
        range: Range,
    },
}

/// Languages with reference facts beyond calls.
pub fn is_ref_language(lang: &str) -> bool {
    matches!(
        lang,
        "python"
            | "go"
            | "java"
            | "rust"
            | "csharp"
            | "kotlin"
            | "ruby"
            | "php"
            | "swift"
            | "scala"
            | "dart"
            | "c"
            | "cpp"
    )
}

/// A field declaration: its name and the node that declares it.
pub struct FieldDecl<'t> {
    pub name: Node<'t>,
    pub decl: Node<'t>,
}

pub fn range_of(n: &Node) -> Range {
    let (s, e) = (n.start_pos(), n.end_pos());
    Range {
        start_line: s.row as i64 + 1,
        start_col: s.column as i64 + 1,
        end_line: e.row as i64 + 1,
        end_col: e.column as i64 + 1,
    }
}

fn is(a: Option<Node>, b: &Node) -> bool {
    a.is_some_and(|a| a.start() == b.start() && a.end() == b.end() && a.kind() == b.kind())
}

fn is_comment(n: &Node) -> bool {
    n.kind().contains("comment")
}

/// Nodes of a bare name per language (PHP names are types and calls; its variables are the names).
fn ids(lang: &str) -> &'static [&'static str] {
    match lang {
        "kotlin" => &["simple_identifier", "interpolated_identifier"],
        "ruby" => &["identifier", "constant"],
        "php" => &["variable_name"],
        "swift" => &["simple_identifier"],
        "dart" => &["identifier", "identifier_dollar_escaped"],
        _ => &["identifier"],
    }
}

/// The node before a Dart selector: the primary or selector it applies to.
fn prev_named<'t>(n: &Node<'t>) -> Option<Node<'t>> {
    let mut p = n.prev_named_sibling();
    while let Some(x) = p.filter(is_comment) {
        p = x.prev_named_sibling();
    }
    p
}

/// A Dart argument selector: (x) after a called name or member.
fn is_args(n: Option<Node>) -> bool {
    n.is_some_and(|n| {
        n.kind() == "selector" && named(Some(n)).iter().any(|c| c.kind() == "argument_part")
    })
}

fn is_dart_selector(t: &str) -> bool {
    matches!(
        t,
        "selector" | "unconditional_assignable_selector" | "conditional_assignable_selector"
    )
}

/// A Dart name or member selector called by the argument selector after it: its identifier is a call site.
fn dart_called(n: &Node) -> bool {
    let mut next = n.next_named_sibling();
    while let Some(x) = next.filter(is_comment) {
        next = x.next_named_sibling();
    }
    is_args(next) && (n.kind() == "identifier" || is_dart_selector(n.kind()))
}

pub struct Member<'t> {
    pub of: Option<Node<'t>>,
    pub name: Node<'t>,
    pub text: String,
}

/// The object and the member name of a member access, or None for other nodes.
pub fn member_of<'t>(lang: &str, n: Node<'t>) -> Option<Member<'t>> {
    let f = |x: &str| n.field(x);
    let (of, name): (Option<Node<'t>>, Option<Node<'t>>) = match (lang, n.kind()) {
        ("python", "attribute") => (f("object"), f("attribute")),
        ("go", "selector_expression") => (f("operand"), f("field")),
        ("java", "field_access") => (f("object"), f("field")),
        ("rust", "field_expression") => (f("value"), f("field")),
        ("rust", "scoped_identifier") => (f("path"), f("name")),
        ("ruby", "scope_resolution") => (f("scope"), f("name")),
        ("csharp", "member_access_expression") => (
            f("expression").or_else(|| {
                n.children()
                    .into_iter()
                    .find(|c| c.kind() == "this" || c.kind() == "base")
            }),
            f("name"),
        ),
        ("kotlin", "navigation_expression" | "directly_assignable_expression") => {
            let kids = named(Some(n));
            let suffix = kids
                .iter()
                .find(|c| c.kind() == "navigation_suffix")
                .copied();
            (
                kids.first().copied(),
                named(suffix)
                    .into_iter()
                    .find(|c| c.kind() == "simple_identifier"),
            )
        }
        ("php", "member_access_expression" | "nullsafe_member_access_expression") => {
            (f("object"), f("name"))
        }
        ("php", "scoped_property_access_expression") => (f("scope"), f("name")),
        ("php", "class_constant_access_expression") => {
            let kids = named(Some(n));
            (kids.first().copied(), kids.get(1).copied())
        }
        ("ruby", "instance_variable") => {
            let t = n.text();
            return Some(Member {
                of: None,
                name: n,
                text: js::slice_utf16(&t, 1, js::utf16_len(&t)),
            });
        }
        ("swift", "navigation_expression") => (
            f("target"),
            named(f("suffix"))
                .into_iter()
                .find(|c| c.kind() == "simple_identifier"),
        ),
        ("scala", "field_expression") => {
            let name = f("field");
            if name.is_none_or(|x| x.kind() != "identifier") {
                return None;
            }
            (f("value"), name)
        }
        ("c" | "cpp", "field_expression") => (f("argument"), f("field")),
        ("cpp", "qualified_identifier") => (f("scope"), f("name")),
        ("dart", t) if is_dart_selector(t) => {
            let sel = if t == "selector" {
                named(Some(n)).first().copied()
            } else {
                Some(n)
            };
            let sel = sel.filter(|s| s.kind().ends_with("assignable_selector"))?;
            (
                prev_named(&n),
                named(Some(sel))
                    .into_iter()
                    .find(|c| c.kind() == "identifier"),
            )
        }
        _ => return None,
    };
    let (of, name) = (of?, name?);
    Some(Member {
        of: Some(of),
        name,
        text: re!(r"^\$").replace_first(&name.text(), ""),
    })
}

/// The receiver expression of a member access: this, self, a name or a chain.
fn receiver(lang: &str, n: &Node, of: Option<Node>, self_names: &[&str]) -> Option<Expr> {
    if lang == "ruby" && n.kind() == "instance_variable" {
        return Some(Expr::This { pos: n.start() });
    }
    expr_of(lang, of, self_names)
}

/// The called name of a call node: its identifier is a call site, not an occurrence.
fn callee_name<'t>(lang: &str, n: Node<'t>) -> Option<Node<'t>> {
    let f = match (lang, n.kind()) {
        ("java", "method_invocation")
        | (
            "php",
            "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression",
        ) => return n.field("name"),
        ("java" | "csharp", "object_creation_expression") => return n.field("type"),
        ("php", "object_creation_expression") => {
            return named(Some(n))
                .into_iter()
                .find(|c| c.kind() == "name" || c.kind() == "qualified_name");
        }
        ("ruby", "call") => return n.field("method"),
        ("rust", "macro_invocation") => return n.field("macro"),
        ("kotlin" | "swift", "call_expression") => named(Some(n)).first().copied(),
        ("scala", "instance_expression") => return named(Some(n)).first().copied(),
        ("cpp", "new_expression") => return n.field("type"),
        ("scala" | "c" | "cpp" | "go" | "rust", "call_expression")
        | ("python", "call")
        | ("csharp", "invocation_expression")
        | ("php", "function_call_expression") => n.field("function"),
        _ => return None,
    };
    let f = f?;
    Some(member_of(lang, f).map_or(f, |m| m.name))
}

fn assign_left(t: &str) -> bool {
    matches!(
        t,
        "assignment"
            | "augmented_assignment"
            | "assignment_statement"
            | "assignment_expression"
            | "operator_assignment"
            | "compound_assignment_expr"
            | "augmented_assignment_expression"
    )
}

fn is_write(n: &Node) -> bool {
    let mut c = *n;
    let mut p = n.parent();
    while let Some(x) = p {
        if !matches!(
            x.kind(),
            "expression_list"
                | "pattern_list"
                | "tuple_pattern"
                | "list_pattern"
                | "parenthesized_expression"
                | "left_assignment_list"
                | "list_literal"
                | "tuple_expression"
                | "directly_assignable_expression"
                | "assignable_expression"
        ) {
            break;
        }
        c = x;
        p = x.parent();
    }
    let Some(p) = p else { return false };
    if assign_left(p.kind()) {
        return is(
            p.field("left").or_else(|| {
                if p.kind() == "assignment" {
                    named(Some(p)).first().copied()
                } else {
                    None
                }
            }),
            &c,
        );
    }
    if p.kind() == "infix_expression" {
        return re!(r"^([+\-*/%&|^]|<<|>>|\+\+|--|:::?)?=$")
            .test(&p.field("operator").map(|o| o.text()).unwrap_or_default())
            && is(p.field("left"), &c);
    }
    if matches!(
        p.kind(),
        "postfix_unary_expression"
            | "prefix_unary_expression"
            | "postfix_expression"
            | "prefix_expression"
            | "unary_expression"
    ) {
        return p.children().iter().any(|t| {
            matches!(
                t.kind(),
                "++" | "--" | "postfix_operator" | "increment_operator"
            )
        });
    }
    matches!(
        p.kind(),
        "update_expression" | "inc_statement" | "dec_statement"
    )
}

/// True for a name a declaration introduces (the name field of its parent), parameters and keyword names.
fn declares(lang: &str, n: &Node) -> bool {
    let Some(p) = n.parent() else { return false };
    if is(p.field("name"), n) {
        return true;
    }
    if lang == "kotlin" {
        return matches!(
            p.kind(),
            "class_declaration"
                | "object_declaration"
                | "type_alias"
                | "function_declaration"
                | "parameter"
                | "class_parameter"
                | "variable_declaration"
                | "lambda_parameters"
                | "import_alias"
                | "enum_entry"
                | "type_parameter"
        );
    }
    match lang {
        "swift" => return p.kind() == "pattern" || is(p.field("bound_identifier"), n),
        "scala" => {
            if p.kind().ends_with("pattern") {
                return !re!("^[A-Z]").test(&n.text()) && !is(p.field("type"), n);
            }
            if p.kind() == "enumerator" {
                return is(named(Some(p)).first().copied(), n)
                    && p.children()
                        .iter()
                        .any(|c| c.kind() == "<-" || c.kind() == "=");
            }
            return is(p.field("pattern"), n) || is(p.field("parameters"), n);
        }
        "dart" => {
            if matches!(
                p.kind(),
                "initialized_identifier" | "static_final_declaration"
            ) {
                return is(named(Some(p)).first().copied(), n);
            }
            return matches!(
                p.kind(),
                "formal_parameter" | "constructor_param" | "catch_parameters" | "for_loop_parts"
            );
        }
        "c" | "cpp" => {
            return is(p.field("declarator"), n)
                || matches!(
                    p.kind(),
                    "reference_declarator" | "structured_binding_declarator"
                );
        }
        _ => {}
    }
    if lang == "rust" && p.kind() == "struct_expression" {
        return false;
    }
    if lang == "rust"
        && ((p.kind() == "impl_item" && is(p.field("type"), n)) || is(p.field("pattern"), n))
    {
        return true;
    }
    matches!(
        p.kind(),
        "parameters"
            | "lambda_parameters"
            | "global_statement"
            | "nonlocal_statement"
            | "typed_parameter"
            | "list_splat_pattern"
            | "dictionary_splat_pattern"
            | "method_parameters"
            | "block_parameters"
            | "closure_parameters"
    )
}

fn is_type_node(t: &str) -> bool {
    matches!(
        t,
        "type_identifier" | "scoped_type_identifier" | "qualified_type" | "user_type"
    )
}

/// A type position: the type of a declaration, cast or pattern, a base list or a type argument; PHP Foo:: scopes.
fn type_position(lang: &str, n: &Node) -> bool {
    let Some(p) = n.parent() else { return false };
    if matches!(
        p.kind(),
        "base_list"
            | "base_clause"
            | "class_interface_clause"
            | "type_argument_list"
            | "type_arguments"
            | "delegation_specifier"
            | "named_type"
            | "superclass"
    ) {
        return true;
    }
    if matches!(lang, "csharp" | "php" | "rust" | "c" | "cpp")
        && (is(p.field("type"), n) || is(p.field("returns"), n) || is(p.field("return_type"), n))
    {
        return true;
    }
    if lang == "php" {
        let scope = is(p.field("scope"), n)
            || (p.kind() == "class_constant_access_expression"
                && is(named(Some(p)).first().copied(), n));
        return (n.kind() == "name" || n.kind() == "qualified_name")
            && (scope || (p.kind() == "binary_expression" && is(p.field("right"), n)));
    }
    false
}

fn import(out: &mut Vec<Occurrence>, name: Option<Node>, local: Option<String>) {
    if let (Some(name), Some(local)) = (name, local)
        && !local.is_empty()
    {
        out.push(Occurrence::Import {
            local,
            pos: name.start(),
            range: range_of(&name),
        });
    }
}

/// Local names a Rust use declaration binds, at the node naming each.
fn rust_uses(n: Option<Node>, out: &mut Vec<Occurrence>) {
    let Some(n) = n else { return };
    match n.kind() {
        "identifier" => out.push(Occurrence::Import {
            local: n.text(),
            pos: n.start(),
            range: range_of(&n),
        }),
        "scoped_identifier" => rust_uses(n.field("name"), out),
        "use_as_clause" => {
            let path = n.field("path");
            let last = if path.is_some_and(|p| p.kind() == "scoped_identifier") {
                field(path, "name")
            } else {
                path
            };
            if let (Some(last), Some(alias)) = (last, n.field("alias")) {
                out.push(Occurrence::Import {
                    local: alias.text(),
                    pos: last.start(),
                    range: range_of(&last),
                });
            }
        }
        "scoped_use_list" => rust_uses(n.field("list"), out),
        "use_list" => {
            for c in named(Some(n)) {
                rust_uses(Some(c), out);
            }
        }
        _ => {}
    }
}

/// Import occurrences of an import node, or None when the node is no import of the language.
fn imports(lang: &str, n: Node) -> Option<Vec<Occurrence>> {
    let mut out = Vec::new();
    match (lang, n.kind()) {
        ("java", "import_declaration") => {
            let path = named(Some(n))
                .into_iter()
                .find(|c| c.kind() == "scoped_identifier" || c.kind() == "identifier");
            let last = if path.is_some_and(|p| p.kind() == "scoped_identifier") {
                field(path, "name")
            } else {
                path
            };
            if !n.children().iter().any(|c| c.kind() == "asterisk") {
                import(&mut out, last, last.map(|l| l.text()));
            }
        }
        ("python", "import_from_statement") => {
            for item in n.fields("name") {
                let aliased = item.kind() == "aliased_import";
                let name = if aliased {
                    item.field("name")
                } else {
                    Some(item)
                };
                import(
                    &mut out,
                    name,
                    if aliased {
                        item.field("alias").map(|a| a.text())
                    } else {
                        Some(item.text())
                    },
                );
            }
        }
        ("rust", "use_declaration") => rust_uses(n.field("argument"), &mut out),
        ("kotlin", "import_list") => {
            for h in named(Some(n)) {
                if h.kind() != "import_header" || re!(r"\.\*\s*$").test(&h.text()) {
                    continue;
                }
                let last = named(
                    named(Some(h))
                        .into_iter()
                        .find(|c| c.kind() == "identifier"),
                )
                .last()
                .copied();
                let alias = named(
                    named(Some(h))
                        .into_iter()
                        .find(|c| c.kind() == "import_alias"),
                )
                .first()
                .map(|a| a.text());
                import(&mut out, last, alias.or_else(|| last.map(|l| l.text())));
            }
        }
        ("php", "namespace_use_declaration") => {
            for clause in n.descendants_of_type(&["namespace_use_clause"]) {
                let target = named(Some(clause))
                    .into_iter()
                    .find(|c| c.kind() == "qualified_name" || c.kind() == "name");
                let last = if target.is_some_and(|t| t.kind() == "qualified_name") {
                    named(target).last().copied()
                } else {
                    target
                };
                import(
                    &mut out,
                    last,
                    clause
                        .field("alias")
                        .map(|a| a.text())
                        .or_else(|| last.map(|l| l.text())),
                );
            }
        }
        ("scala", "import_declaration") => {
            let selectors = named(Some(n))
                .into_iter()
                .find(|c| c.kind() == "namespace_selectors");
            match selectors {
                None => {
                    if !named(Some(n))
                        .iter()
                        .any(|c| c.kind() == "namespace_wildcard")
                    {
                        let last = n.fields("path").last().copied();
                        import(&mut out, last, last.map(|l| l.text()));
                    }
                }
                Some(sel) => {
                    for s in named(Some(sel)) {
                        if s.kind() == "identifier" {
                            import(&mut out, Some(s), Some(s.text()));
                        } else if (s.kind() == "arrow_renamed_identifier"
                            || s.kind() == "as_renamed_identifier")
                            && s.field("alias").map(|a| a.text()).as_deref() != Some("_")
                        {
                            import(
                                &mut out,
                                s.field("name"),
                                s.field("alias").map(|a| a.text()),
                            );
                        }
                    }
                }
            }
        }
        ("swift", "import_declaration")
        | ("dart", "import_or_export" | "library_name" | "part_directive" | "part_of_directive")
        | ("c" | "cpp", "preproc_include")
        | ("cpp", "using_declaration")
        | ("python", "import_statement")
        | ("go", "import_declaration") => {}
        _ => return None,
    }
    Some(out)
}

fn is_skip(t: &str) -> bool {
    matches!(
        t,
        "import_statement"
            | "package_clause"
            | "package_declaration"
            | "using_directive"
            | "namespace_definition"
            | "package_header"
            | "mod_item"
            | "extern_crate_declaration"
            | "attribute_list"
    )
}

struct Collector<'a> {
    lang: &'a str,
    self_names: &'a [&'a str],
    ids: &'static [&'static str],
    out: Vec<Occurrence>,
}

impl Collector<'_> {
    fn php_scope(&self, of: &Node) -> bool {
        self.lang == "php" && (of.kind() == "name" || of.kind() == "qualified_name")
    }

    fn visit(&mut self, n: Node, mut in_type: bool) {
        let lang = self.lang;
        if is_comment(&n) {
            return;
        }
        if lang == "cpp" && n.kind() == "namespace_definition" {
            if let Some(body) = n.field("body") {
                self.visit(body, in_type);
            }
            return;
        }
        if is_skip(n.kind()) {
            return;
        }
        if let Some(imported) = imports(lang, n) {
            self.out.extend(imported);
            return;
        }
        if !in_type && type_position(lang, &n) {
            in_type = true;
        }
        if (is_type_node(n.kind()) || (in_type && n.kind() == "qualified_name"))
            && !declares(lang, &n)
        {
            let name = if n.kind() == "type_identifier" {
                n
            } else {
                n.field("name").unwrap_or(n)
            };
            if let Some(ty) = type_ref(Some(n)) {
                self.out.push(Occurrence::Type {
                    ty,
                    pos: n.start(),
                    range: range_of(&name),
                });
            }
            return;
        }
        if lang == "python" && n.kind() == "type" {
            for c in named(Some(n)) {
                self.visit(c, true);
            }
            return;
        }
        let callee = callee_name(lang, n);
        if let Some(m) = member_of(lang, n) {
            if let Some(recv) = receiver(lang, &n, m.of, self.self_names) {
                if in_type {
                    if let Some(ty) = type_ref(Some(n)) {
                        self.out.push(Occurrence::Type {
                            ty,
                            pos: n.start(),
                            range: range_of(&m.name),
                        });
                    }
                } else {
                    self.out.push(Occurrence::Member {
                        recv,
                        name: m.text.clone(),
                        pos: n.start(),
                        range: range_of(&m.name),
                        write: is_write(&n),
                    });
                }
            }
            if let Some(of) = m.of.filter(|_| lang != "dart") {
                let t = in_type || self.php_scope(&of);
                self.visit(of, t);
            }
            return;
        }
        if (self.ids.contains(&n.kind()) || (in_type && lang == "php" && n.kind() == "name"))
            && !declares(lang, &n)
            && !self.self_names.contains(&n.text().as_str())
        {
            if in_type {
                self.out.push(Occurrence::Type {
                    ty: TypeRef {
                        name: n.text(),
                        qualifier: None,
                    },
                    pos: n.start(),
                    range: range_of(&n),
                });
            } else {
                self.out.push(Occurrence::Name {
                    name: n.text(),
                    pos: n.start(),
                    range: range_of(&n),
                    write: is_write(&n),
                });
            }
            return;
        }
        for c in named(Some(n)) {
            if let Some(cl) = callee
                && is(Some(cl), &c)
            {
                continue;
            }
            if lang == "dart" && dart_called(&c) {
                continue;
            }
            if let Some(cl) = callee
                && let Some(cm) = member_of(lang, c)
                && is(Some(cm.name), &cl)
            {
                if let Some(of) = cm.of {
                    let t = in_type || self.php_scope(&of);
                    self.visit(of, t);
                }
                continue;
            }
            self.visit(c, in_type);
        }
    }
}

pub fn collect_occurrences(lang: &str, root: Node, self_names: &[&str]) -> Vec<Occurrence> {
    if !is_ref_language(lang) {
        return Vec::new();
    }
    let mut c = Collector {
        lang,
        self_names,
        ids: ids(lang),
        out: Vec::new(),
    };
    c.visit(root, false);
    c.out
}

/// Fields of a class body: Java, C#, Kotlin and PHP members, Go and Rust struct fields, Ruby instance variables.
pub fn field_decls<'t>(lang: &str, root: Node<'t>) -> Vec<FieldDecl<'t>> {
    fn visit<'t>(
        lang: &str,
        n: Node<'t>,
        cls: Option<Node<'t>>,
        out: &mut Vec<FieldDecl<'t>>,
        ruby_seen: &mut HashSet<String>,
    ) {
        let p = n.parent();
        let pk = p.map(|p| p.kind()).unwrap_or("");
        let mut push = |name: Option<Node<'t>>| {
            if let Some(name) = name {
                out.push(FieldDecl { name, decl: n });
            }
        };
        match (lang, n.kind()) {
            ("java", "field_declaration") => {
                if pk == "class_body" {
                    for d in n.fields("declarator") {
                        push(d.field("name"));
                    }
                }
            }
            ("go", "field_declaration") => {
                if p.and_then(|p| p.parent())
                    .is_some_and(|g| g.kind() == "struct_type")
                {
                    for name in n.fields("name") {
                        push(Some(name));
                    }
                }
            }
            ("rust", "field_declaration") => {
                if pk == "field_declaration_list" {
                    push(n.field("name"));
                }
            }
            ("csharp", "field_declaration") => {
                for d in named(
                    named(Some(n))
                        .into_iter()
                        .find(|c| c.kind() == "variable_declaration"),
                )
                .into_iter()
                .filter(|c| c.kind() == "variable_declarator")
                {
                    push(d.field("name"));
                }
            }
            ("csharp", "property_declaration") => push(n.field("name")),
            ("kotlin", "property_declaration") => {
                if pk == "class_body" {
                    push(
                        named(
                            named(Some(n))
                                .into_iter()
                                .find(|c| c.kind() == "variable_declaration"),
                        )
                        .into_iter()
                        .find(|c| c.kind() == "simple_identifier"),
                    );
                }
            }
            ("kotlin", "class_parameter") => {
                if named(Some(n))
                    .iter()
                    .any(|c| c.kind() == "binding_pattern_kind")
                {
                    push(
                        named(Some(n))
                            .into_iter()
                            .find(|c| c.kind() == "simple_identifier"),
                    );
                }
            }
            ("php", "property_declaration") => {
                for el in named(Some(n))
                    .into_iter()
                    .filter(|c| c.kind() == "property_element")
                {
                    push(
                        named(
                            el.field("name")
                                .or_else(|| named(Some(el)).first().copied()),
                        )
                        .first()
                        .copied(),
                    );
                }
            }
            ("php", "property_promotion_parameter") => {
                push(named(n.field("name")).first().copied())
            }
            ("swift", "property_declaration") => {
                if pk == "class_body" {
                    for pat in n.fields("name") {
                        push(pat.field("bound_identifier"));
                    }
                }
            }
            ("scala", "val_definition" | "var_definition") => {
                let name = n.field("pattern");
                if pk == "template_body" && name.is_some_and(|x| x.kind() == "identifier") {
                    push(name);
                }
            }
            ("scala", "class_parameter") => {
                let is_case = p
                    .and_then(|p| p.parent())
                    .is_some_and(|g| g.children().iter().any(|c| c.kind() == "case"));
                let name = n.field("name");
                if name.is_some()
                    && (is_case
                        || n.children()
                            .iter()
                            .any(|c| c.kind() == "val" || c.kind() == "var"))
                {
                    push(name);
                }
            }
            ("dart", "declaration") => {
                if pk == "class_body" {
                    for list in named(Some(n)).into_iter().filter(|c| {
                        c.kind() == "initialized_identifier_list"
                            || c.kind() == "static_final_declaration_list"
                    }) {
                        for d in named(Some(list)) {
                            let name = named(Some(d)).first().copied();
                            if name.is_some_and(|x| x.kind() == "identifier") {
                                push(name);
                            }
                        }
                    }
                }
            }
            ("c" | "cpp", "field_declaration") => {
                if pk == "field_declaration_list" {
                    for d in n.fields("declarator") {
                        let mut cur = Some(d);
                        while let Some(x) = cur {
                            if x.kind() == "field_identifier" || x.kind() == "function_declarator" {
                                break;
                            }
                            cur = x
                                .field("declarator")
                                .or_else(|| named(Some(x)).first().copied());
                        }
                        if cur.is_some_and(|x| x.kind() == "field_identifier") {
                            push(cur);
                        }
                    }
                }
            }
            ("ruby", "assignment" | "operator_assignment") => {
                let left = n.field("left");
                if let (Some(cls), Some(left)) =
                    (cls, left.filter(|l| l.kind() == "instance_variable"))
                {
                    let key = format!("{}:{}", cls.start(), left.text());
                    if ruby_seen.insert(key) {
                        push(Some(left));
                    }
                }
            }
            _ => {}
        }
        let inner = if lang == "ruby" && (n.kind() == "class" || n.kind() == "module") {
            Some(n)
        } else {
            cls
        };
        for c in named(Some(n)) {
            visit(lang, c, inner, out, ruby_seen);
        }
    }
    let mut out = Vec::new();
    visit(lang, root, None, &mut out, &mut HashSet::new());
    out
}
