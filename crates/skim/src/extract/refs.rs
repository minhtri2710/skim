//! Every identifier of a TS/JS file the checker binds to a project symbol (src/extract/refs.ts): calls, reads,
//! writes, type positions and import or export clauses, with the identifier's exact range.
use std::collections::HashMap;

use tsrs_ast::{self as ast, Kind, Node, Symbol};
use tsrs_core::P;

use super::program::Project;
use super::symbols::{Checkers, Ck, SymbolTable, anchor_of, file_name_of, resolve_alias};
use super::util::{
    children, decl_name, end, expression, parent, range_of, skip_cast, start,
    ts5_is_declaration_statement, ts5_is_expression, ts5_is_statement, ts5_is_type_node,
};
use skim_core::model::{DYNAMIC_MEMBER_ACCESS, Provenance, RefFact};
use skim_core::sort::sort_by;

fn is_import_name(n: P<Node>) -> bool {
    matches!(
        n.kind(),
        Kind::ImportSpecifier | Kind::ExportSpecifier | Kind::ImportClause
    )
}

/// True for the name of the declaration itself (not an occurrence that uses it); import and export names are uses.
fn declares_name(id: P<Node>) -> bool {
    let Some(p) = parent(id) else { return false };
    if is_import_name(p) || p.kind() == Kind::NamespaceImport {
        return false;
    }
    let decl = ts5_is_declaration_statement(p)
        || matches!(
            p.kind(),
            Kind::VariableDeclaration
                | Kind::Parameter
                | Kind::PropertyAssignment
                | Kind::MethodDeclaration
                | Kind::PropertyDeclaration
                | Kind::BindingElement
                | Kind::FunctionExpression
                | Kind::ClassExpression
                | Kind::MethodSignature
                | Kind::PropertySignature
                | Kind::GetAccessor
                | Kind::SetAccessor
                | Kind::EnumMember
                | Kind::TypeParameter
        );
    decl && decl_name(p) == Some(id)
}

fn is_assignment_target(n: P<Node>) -> bool {
    let mut child = n;
    let mut p = parent(n);
    while let Some(x) = p {
        match x.kind() {
            Kind::PropertyAccessExpression if x.as_property_access_expression().name == child => {}
            Kind::ParenthesizedExpression | Kind::NonNullExpression => {}
            Kind::BinaryExpression => {
                let b = x.as_binary_expression();
                return skip_cast(b.left) == child
                    && ast::is_assignment_operator(b.operator_token.kind());
            }
            Kind::PrefixUnaryExpression => {
                let op = x.as_prefix_unary_expression().operator;
                return op == Kind::PlusPlusToken || op == Kind::MinusMinusToken;
            }
            Kind::PostfixUnaryExpression => {
                let op = x.as_postfix_unary_expression().operator;
                return op == Kind::PlusPlusToken || op == Kind::MinusMinusToken;
            }
            _ => return false,
        }
        child = x;
        p = parent(x);
    }
    false
}

fn kind_of(id: P<Node>) -> &'static str {
    let mut n = id;
    while let Some(p) = parent(n) {
        if is_import_name(n)
            || matches!(
                p.kind(),
                Kind::ImportDeclaration | Kind::ExportDeclaration | Kind::ImportEqualsDeclaration
            )
        {
            return "import";
        }
        if ts5_is_type_node(n) && n.kind() != Kind::ExpressionWithTypeArguments {
            return "type";
        }
        if p.kind() == Kind::HeritageClause {
            let class = parent(p).is_some_and(ast::is_class_like);
            return if class && p.as_heritage_clause().token == Kind::ExtendsKeyword {
                "read"
            } else {
                "type"
            };
        }
        if ts5_is_expression(n)
            && !matches!(n.kind(), Kind::Identifier | Kind::PropertyAccessExpression)
        {
            break;
        }
        if ts5_is_statement(p) || p.kind() == Kind::SourceFile {
            break;
        }
        n = p;
    }
    let callee = parent(id)
        .filter(|p| {
            p.kind() == Kind::PropertyAccessExpression
                && p.as_property_access_expression().name == id
        })
        .unwrap_or(id);
    if let Some(p) = parent(callee) {
        if matches!(
            p.kind(),
            Kind::CallExpression | Kind::NewExpression | Kind::Decorator
        ) && expression(p) == Some(callee)
        {
            return "call";
        }
        if p.kind() == Kind::TaggedTemplateExpression
            && skip_cast(p.as_tagged_template_expression().tag) == callee
        {
            return "call";
        }
    }
    if is_assignment_target(id) {
        "write"
    } else {
        "read"
    }
}

fn decl_of(symbol: Option<P<Symbol>>) -> Option<P<Node>> {
    symbol.and_then(|s| {
        s.value_declaration()
            .or_else(|| s.declarations().first().copied())
    })
}

pub struct RefExtractor<'a, 'p> {
    project: &'p Project,
    symbols: &'a SymbolTable<'p>,
    cx: &'a Checkers<'p>,
}

impl<'a, 'p> RefExtractor<'a, 'p> {
    pub fn new(project: &'p Project, symbols: &'a SymbolTable<'p>, cx: &'a Checkers<'p>) -> Self {
        RefExtractor {
            project,
            symbols,
            cx,
        }
    }

    fn target(&self, decl: P<Node>) -> Result<Option<String>, String> {
        let Some(rel) = self
            .project
            .rel_path(&file_name_of(decl))
            .filter(|r| self.project.is_project_file(r))
        else {
            return Ok(None);
        };
        Ok(self
            .symbols
            .for_file(&rel, self.cx)?
            .at_declaration(start(anchor_of(decl))))
    }

    pub fn for_file(&self, file: &str) -> Result<Vec<RefFact>, String> {
        let sf = self.project.source_file(file)?;
        let ck: Ck = self.cx.of(file)?;
        let table = self.symbols.for_file(file, self.cx)?;
        let mut out: HashMap<String, RefFact> = HashMap::new();
        // the first fact of a position and target wins; what the fact says is only worked out for a new one
        let add = |out: &mut HashMap<String, RefFact>,
                   at: P<Node>,
                   to_id: String,
                   what: &dyn Fn() -> (&'static str, &'static str)| {
            let s = start(at);
            let range = range_of(sf, s, end(at));
            let key = format!("{}:{}:{to_id}", range.start_line, range.start_col);
            out.entry(key).or_insert_with(|| {
                let (kind, detail) = what();
                RefFact {
                    from_id: table.owner_at(s),
                    to_id,
                    kind: kind.into(),
                    range,
                    provenance: Provenance {
                        source: "type".into(),
                        file: file.to_string(),
                        start_line: range.start_line,
                        end_line: range.end_line,
                        confidence: 1.0,
                        detail: detail.into(),
                    },
                }
            });
        };
        let mut stack = vec![sf.as_node()];
        while let Some(node) = stack.pop() {
            // obj["name"] names a member like obj.name; obj[key] may read any member of a project class or enum
            if node.kind() == Kind::ElementAccessExpression {
                let arg = skip_cast(node.as_element_access_expression().argument_expression);
                if ast::is_string_literal_like(arg) || arg.kind() == Kind::NumericLiteral {
                    let s = ck.c().get_symbol_at_location_exported(arg);
                    let sym = resolve_alias(ck.c(), s);
                    if let Some(decl) = decl_of(sym)
                        && let Some(to_id) = self.target(decl)?
                    {
                        let kind = if is_assignment_target(node) {
                            "write"
                        } else {
                            "read"
                        };
                        add(&mut out, arg, to_id, &|| (kind, "checker"));
                    }
                } else {
                    let mut receiver = skip_cast(node.as_element_access_expression().expression);
                    while matches!(
                        receiver.kind(),
                        Kind::ParenthesizedExpression
                            | Kind::AsExpression
                            | Kind::TypeAssertionExpression
                            | Kind::NonNullExpression
                            | Kind::SatisfiesExpression
                    ) {
                        receiver = expression(receiver).expect("wrapped expression");
                    }
                    let t = ck.c().get_type_at_location(receiver);
                    let apparent = ck.c().get_apparent_type(t);
                    if let Some(decl) = decl_of(apparent.symbol())
                        .filter(|d| ast::is_class_like(*d) || d.kind() == Kind::EnumDeclaration)
                        && let Some(to_id) = self.target(decl)?
                    {
                        add(&mut out, arg, to_id, &|| ("read", DYNAMIC_MEMBER_ACCESS));
                    }
                }
            }
            // const { name } = obj names the member name of obj's type
            if node.kind() == Kind::BindingElement
                && let Some(pattern) =
                    parent(node).filter(|p| p.kind() == Kind::ObjectBindingPattern)
            {
                let prop = node.property_name().or_else(|| decl_name(node));
                if let Some(prop) =
                    prop.filter(|p| p.kind() == Kind::Identifier || ast::is_string_literal_like(*p))
                {
                    let t = ck.c().get_type_at_location(pattern);
                    let member = ck.c().get_property_of_type_exported(t, prop.text());
                    if let Some(decl) = decl_of(member)
                        && let Some(to_id) = self.target(decl)?
                    {
                        add(&mut out, prop, to_id, &|| ("read", "checker"));
                    }
                }
            }
            if matches!(node.kind(), Kind::Identifier | Kind::PrivateIdentifier)
                && !declares_name(node)
            {
                let p = parent(node);
                let located = match p {
                    Some(p)
                        if node.kind() == Kind::Identifier
                            && p.kind() == Kind::ShorthandPropertyAssignment
                            && decl_name(p) == Some(node) =>
                    {
                        ck.c().get_shorthand_assignment_value_symbol(Some(p))
                    }
                    _ => ck.c().get_symbol_at_location_exported(node),
                };
                let symbol = resolve_alias(ck.c(), located);
                if let Some(decl) = decl_of(symbol)
                    && let Some(to_id) = self.target(decl)?
                {
                    add(&mut out, node, to_id, &|| {
                        let kind = kind_of(node);
                        // an enum used as a value other than E.member (Object.values(E), z.nativeEnum(E)) may read
                        // every member
                        let member_access = p.is_some_and(|p| {
                            matches!(
                                p.kind(),
                                Kind::PropertyAccessExpression | Kind::ElementAccessExpression
                            ) && expression(p) == Some(node)
                        });
                        let whole = decl.kind() == Kind::EnumDeclaration
                            && kind == "read"
                            && !member_access;
                        (
                            kind,
                            if whole {
                                DYNAMIC_MEMBER_ACCESS
                            } else {
                                "checker"
                            },
                        )
                    });
                }
            }
            stack.extend(children(node).into_iter().rev());
        }
        Ok(sort_by(out.into_values().collect(), |r| {
            skim_core::keys![r.range.start_line, r.range.start_col, &r.to_id]
        }))
    }
}
