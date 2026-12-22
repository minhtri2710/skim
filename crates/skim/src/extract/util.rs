//! Small AST helpers shared by the TypeScript extractors.
use skim_core::model::Range;
use tsrs_ast::{self as ast, Kind, Node, NodeFlags, SourceFile};
use tsrs_core::P;
use tsrs_scanner::{
    get_ecma_line_and_utf16_character_of_position, get_ecma_line_of_position,
    get_source_text_of_node_from_source_file, get_token_pos_of_node,
};

/// node.getStart(sf): the position of the node's first token.
pub fn start(n: P<Node>) -> u32 {
    let sf = ast::get_source_file_of_node(n).expect("node in a file");
    get_token_pos_of_node(n, sf, false)
}

pub fn end(n: P<Node>) -> u32 {
    n.end().expect_source("parsed node")
}

/// 1-based line of a position (lineOf), from the line map alone: the UTF-16 column costs the length of the line before
/// the position, which on a minified one-line file made every call quadratic.
pub fn line_of(sf: P<SourceFile>, pos: u32) -> i64 {
    get_ecma_line_of_position(&*sf, pos) as i64 + 1
}

/// node.getText(sf).
pub fn text_of(sf: P<SourceFile>, n: P<Node>) -> String {
    get_source_text_of_node_from_source_file(sf, n, false)
}

/// A node the tsrs parser synthesized from JSDoc (a reparsed @import, @typedef or type annotation). TypeScript 5 keeps
/// these in JSDoc, where ts.forEachChild never goes, so the extractors do not visit them.
pub fn is_reparsed(n: P<Node>) -> bool {
    n.flags().intersects(NodeFlags::Reparsed)
}

/// The children ts.forEachChild visits, in order: without reparsed JSDoc nodes, and with a cast the tsrs parser wraps
/// around a JSDoc-typed expression replaced by the expression.
pub fn children(n: P<Node>) -> Vec<P<Node>> {
    let mut v = Vec::new();
    n.for_each_child_static(&mut |c| {
        if !is_reparsed(c) {
            v.push(skip_cast(c));
        }
        false
    });
    v
}

/// An as or satisfies expression the tsrs parser made from a JSDoc @type or @satisfies tag (TypeScript 5 has none).
pub fn is_jsdoc_cast(n: P<Node>) -> bool {
    matches!(n.kind(), Kind::AsExpression | Kind::SatisfiesExpression)
        && n.type_node().is_some_and(is_reparsed)
}

pub fn skip_cast(mut n: P<Node>) -> P<Node> {
    while is_jsdoc_cast(n) {
        n = n.expression().expect("cast expression");
    }
    n
}

/// node.parent as TypeScript 5 has it (above any JSDoc cast).
pub fn parent(n: P<Node>) -> Option<P<Node>> {
    let mut p = n.parent()?;
    while is_jsdoc_cast(p) {
        p = p.parent()?;
    }
    Some(p)
}

/// node.initializer: None for kinds without one.
pub fn initializer(n: P<Node>) -> Option<P<Node>> {
    let has = matches!(
        n.kind(),
        Kind::VariableDeclaration
            | Kind::Parameter
            | Kind::BindingElement
            | Kind::PropertyDeclaration
            | Kind::PropertySignature
            | Kind::PropertyAssignment
            | Kind::EnumMember
            | Kind::ForStatement
            | Kind::ForInStatement
            | Kind::ForOfStatement
            | Kind::JsxAttribute
    );
    if has {
        n.initializer().map(skip_cast)
    } else {
        None
    }
}

/// node.expression: None for kinds without one.
pub fn expression(n: P<Node>) -> Option<P<Node>> {
    let has = matches!(
        n.kind(),
        Kind::PropertyAccessExpression
            | Kind::ElementAccessExpression
            | Kind::ParenthesizedExpression
            | Kind::CallExpression
            | Kind::NewExpression
            | Kind::ExpressionWithTypeArguments
            | Kind::ComputedPropertyName
            | Kind::NonNullExpression
            | Kind::TypeAssertionExpression
            | Kind::AsExpression
            | Kind::SatisfiesExpression
            | Kind::TypeOfExpression
            | Kind::SpreadAssignment
            | Kind::SpreadElement
            | Kind::TemplateSpan
            | Kind::DeleteExpression
            | Kind::VoidExpression
            | Kind::AwaitExpression
            | Kind::YieldExpression
            | Kind::PartiallyEmittedExpression
            | Kind::IfStatement
            | Kind::DoStatement
            | Kind::WhileStatement
            | Kind::WithStatement
            | Kind::ForInStatement
            | Kind::ForOfStatement
            | Kind::SwitchStatement
            | Kind::CaseClause
            | Kind::ExpressionStatement
            | Kind::ReturnStatement
            | Kind::ThrowStatement
            | Kind::ExternalModuleReference
            | Kind::ExportAssignment
            | Kind::Decorator
            | Kind::JsxExpression
            | Kind::JsxSpreadAttribute
    );
    if has {
        n.expression().map(skip_cast)
    } else {
        None
    }
}

/// A modifier written in the source (ts.getModifiers), not one the parser made from a JSDoc tag.
pub fn has_modifier(n: P<Node>, kind: Kind) -> bool {
    n.modifier_nodes()
        .iter()
        .any(|m| m.kind() == kind && !is_reparsed(*m))
}

/// ts.getDecorators.
pub fn decorators(n: P<Node>) -> Vec<P<Node>> {
    if !ast::can_have_decorators(n) {
        return Vec::new();
    }
    n.decorators()
        .into_iter()
        .filter(|d| !is_reparsed(*d))
        .collect()
}

/// The text of a name that ts.PropertyName/BindingName .text gives: identifiers, private names, string and numeric
/// literals.
pub fn name_text(n: Option<P<Node>>) -> Option<&'static str> {
    let n = n?;
    matches!(
        n.kind(),
        Kind::Identifier
            | Kind::PrivateIdentifier
            | Kind::StringLiteral
            | Kind::NoSubstitutionTemplateLiteral
            | Kind::NumericLiteral
    )
    .then(|| n.text())
}

/// 1-based range of [start, end) (rangeOf).
pub fn range_of(sf: P<SourceFile>, start: u32, end: u32) -> Range {
    let (sl, sc) = get_ecma_line_and_utf16_character_of_position(&*sf, start);
    let (el, ec) = get_ecma_line_and_utf16_character_of_position(&*sf, end);
    Range {
        start_line: sl as i64 + 1,
        start_col: sc as i64 + 1,
        end_line: el as i64 + 1,
        end_col: ec as i64 + 1,
    }
}

/// The declaration's own name node, as (node as NamedDeclaration).name: none for the assignment, call and export
/// assignment forms tsrs names from their expression.
pub fn decl_name(n: P<Node>) -> Option<P<Node>> {
    match n.kind() {
        Kind::BinaryExpression | Kind::CallExpression | Kind::ExportAssignment => None,
        _ => n.name(),
    }
}

/// ts.isTypeNode of TypeScript 5 (isTypeNodeKind), which counts an ExpressionWithTypeArguments.
pub fn ts5_is_type_node(n: P<Node>) -> bool {
    matches!(
        n.kind(),
        Kind::TypePredicate
            | Kind::TypeReference
            | Kind::FunctionType
            | Kind::ConstructorType
            | Kind::TypeQuery
            | Kind::TypeLiteral
            | Kind::ArrayType
            | Kind::TupleType
            | Kind::OptionalType
            | Kind::RestType
            | Kind::UnionType
            | Kind::IntersectionType
            | Kind::ConditionalType
            | Kind::InferType
            | Kind::ParenthesizedType
            | Kind::ThisType
            | Kind::TypeOperator
            | Kind::IndexedAccessType
            | Kind::MappedType
            | Kind::LiteralType
            | Kind::NamedTupleMember
            | Kind::TemplateLiteralType
            | Kind::TemplateLiteralTypeSpan
            | Kind::ImportType
            | Kind::AnyKeyword
            | Kind::UnknownKeyword
            | Kind::NumberKeyword
            | Kind::BigIntKeyword
            | Kind::ObjectKeyword
            | Kind::BooleanKeyword
            | Kind::StringKeyword
            | Kind::SymbolKeyword
            | Kind::VoidKeyword
            | Kind::UndefinedKeyword
            | Kind::NeverKeyword
            | Kind::IntrinsicKeyword
            | Kind::ExpressionWithTypeArguments
            | Kind::JSDocAllType
            | Kind::JSDocNullableType
            | Kind::JSDocNonNullableType
            | Kind::JSDocOptionalType
            | Kind::JSDocVariadicType
    )
}

/// ts.isExpression of TypeScript 5 (isExpressionKind over the node without partially emitted wrappers).
pub fn ts5_is_expression(n: P<Node>) -> bool {
    let mut n = n;
    while n.kind() == Kind::PartiallyEmittedExpression {
        n = n.expression().expect("partially emitted expression");
    }
    matches!(
        n.kind(),
        Kind::ConditionalExpression
            | Kind::YieldExpression
            | Kind::ArrowFunction
            | Kind::BinaryExpression
            | Kind::SpreadElement
            | Kind::AsExpression
            | Kind::OmittedExpression
            | Kind::PartiallyEmittedExpression
            | Kind::SatisfiesExpression
            | Kind::PrefixUnaryExpression
            | Kind::PostfixUnaryExpression
            | Kind::DeleteExpression
            | Kind::TypeOfExpression
            | Kind::VoidExpression
            | Kind::AwaitExpression
            | Kind::TypeAssertionExpression
            | Kind::PropertyAccessExpression
            | Kind::ElementAccessExpression
            | Kind::NewExpression
            | Kind::CallExpression
            | Kind::JsxElement
            | Kind::JsxSelfClosingElement
            | Kind::JsxFragment
            | Kind::TaggedTemplateExpression
            | Kind::ArrayLiteralExpression
            | Kind::ParenthesizedExpression
            | Kind::ObjectLiteralExpression
            | Kind::ClassExpression
            | Kind::FunctionExpression
            | Kind::Identifier
            | Kind::PrivateIdentifier
            | Kind::RegularExpressionLiteral
            | Kind::NumericLiteral
            | Kind::BigIntLiteral
            | Kind::StringLiteral
            | Kind::NoSubstitutionTemplateLiteral
            | Kind::TemplateExpression
            | Kind::FalseKeyword
            | Kind::NullKeyword
            | Kind::ThisKeyword
            | Kind::TrueKeyword
            | Kind::SuperKeyword
            | Kind::NonNullExpression
            | Kind::ExpressionWithTypeArguments
            | Kind::MetaProperty
            | Kind::ImportKeyword
            | Kind::MissingDeclaration
    )
}

/// ts.isDeclarationStatement of TypeScript 5.
pub fn ts5_is_declaration_statement(n: P<Node>) -> bool {
    matches!(
        n.kind(),
        Kind::FunctionDeclaration
            | Kind::MissingDeclaration
            | Kind::ClassDeclaration
            | Kind::InterfaceDeclaration
            | Kind::TypeAliasDeclaration
            | Kind::EnumDeclaration
            | Kind::ModuleDeclaration
            | Kind::ImportDeclaration
            | Kind::ImportEqualsDeclaration
            | Kind::ExportDeclaration
            | Kind::ExportAssignment
            | Kind::NamespaceExportDeclaration
    )
}

/// ts.isStatement of TypeScript 5.
pub fn ts5_is_statement(n: P<Node>) -> bool {
    let plain = matches!(
        n.kind(),
        Kind::BreakStatement
            | Kind::ContinueStatement
            | Kind::DebuggerStatement
            | Kind::DoStatement
            | Kind::ExpressionStatement
            | Kind::EmptyStatement
            | Kind::ForInStatement
            | Kind::ForOfStatement
            | Kind::ForStatement
            | Kind::IfStatement
            | Kind::LabeledStatement
            | Kind::ReturnStatement
            | Kind::SwitchStatement
            | Kind::ThrowStatement
            | Kind::TryStatement
            | Kind::VariableStatement
            | Kind::WhileStatement
            | Kind::WithStatement
            | Kind::NotEmittedStatement
    );
    if plain || ts5_is_declaration_statement(n) {
        return true;
    }
    // a block that is not the body of a function, a try or a catch clause
    n.kind() == Kind::Block
        && !n.parent().is_some_and(|p| {
            matches!(p.kind(), Kind::TryStatement | Kind::CatchClause)
                || tsrs_ast::is_function_like(p)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tsrs_ast::SourceFileParseOptions;
    use tsrs_core::{ScriptKind, tspath};

    fn parse(text: &str) -> P<SourceFile> {
        let opts = SourceFileParseOptions {
            file_name: "/a.ts".to_string(),
            path: tspath::Path::new("/a.ts"),
            ..Default::default()
        };
        tsrs_parser::parse_source_file(opts, text, ScriptKind::TS)
    }

    /// line_of counts the ECMAScript terminators the line map does, at every position, as the line of the full
    /// line-and-column answer.
    #[test]
    fn line_of_is_the_line_of_the_position_at_every_terminator() {
        let text = "a\u{2028}b\rc\r\nd\u{2029}é\n😀 x\n";
        let sf = parse(text);
        for pos in 0..=text.len() as u32 {
            if !text.is_char_boundary(pos as usize) {
                continue;
            }
            assert_eq!(
                line_of(sf, pos),
                get_ecma_line_and_utf16_character_of_position(&*sf, pos).0 as i64 + 1,
                "{pos}"
            );
        }
        assert_eq!(line_of(sf, text.find('d').unwrap() as u32), 4);
        assert_eq!(line_of(sf, text.find('x').unwrap() as u32), 6);
    }
}
