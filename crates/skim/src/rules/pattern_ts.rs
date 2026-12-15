//! TypeScript 5 node.getChildren() over tsrs trees, for the pattern matcher: each node's syntax children in visitor
//! order under their TS 5 property names, node arrays as SyntaxLists, and the tokens between them scanned from the text
//! (src/rules/pattern.ts fromTs). The per-kind child table is generated from the tsrs API codec's child property mask
//! (tsrs_api_codec children_property_mask: Go member order, which is the visitor order), with the property names of
//! TypeScript 5. Reparsed JSDoc nodes, which TypeScript 5 keeps in JSDoc, are left out.

use tsrs_ast::{Kind, ModifierList, Node, NodeList};
use tsrs_core::P;

use crate::extract::util::{is_reparsed, skip_cast};

/// A syntax child: a node, or a node array (pos, end, nodes).
pub enum Child {
    Node(P<Node>),
    List(u32, u32, Vec<P<Node>>),
}

type Out = Vec<(&'static str, Child)>;

trait Put {
    fn put(self, name: &'static str, out: &mut Out);
}

impl Put for P<Node> {
    fn put(self, name: &'static str, out: &mut Out) {
        if !is_reparsed(self) {
            out.push((name, Child::Node(skip_cast(self))));
        }
    }
}

impl Put for Option<P<Node>> {
    fn put(self, name: &'static str, out: &mut Out) {
        if let Some(n) = self {
            n.put(name, out);
        }
    }
}

fn list(pos: u32, end: u32, nodes: &[P<Node>]) -> Child {
    Child::List(
        pos,
        end,
        nodes
            .iter()
            .copied()
            .filter(|n| !is_reparsed(*n))
            .map(skip_cast)
            .collect(),
    )
}

impl Put for P<NodeList> {
    fn put(self, name: &'static str, out: &mut Out) {
        out.push((
            name,
            list(
                self.pos().expect_source("parsed list"),
                self.end().expect_source("parsed list"),
                self.nodes(),
            ),
        ));
    }
}

impl Put for Option<P<NodeList>> {
    fn put(self, name: &'static str, out: &mut Out) {
        if let Some(l) = self {
            l.put(name, out);
        }
    }
}

/// TypeScript 5 leaves modifiers undefined when there are none.
fn mods(out: &mut Out, m: Option<P<ModifierList>>) {
    if let Some(m) = m
        && !m.nodes().is_empty()
    {
        out.push((
            "modifiers",
            list(
                m.pos().expect_source("parsed list"),
                m.end().expect_source("parsed list"),
                m.nodes(),
            ),
        ));
    }
}

/// tsrs keeps a member's ? or ! in one postfix token; TypeScript 5 has questionToken and exclamationToken.
fn postfix(t: Option<P<Node>>, out: &mut Out) {
    if let Some(t) = t {
        let name = if t.kind() == Kind::ExclamationToken {
            "exclamationToken"
        } else {
            "questionToken"
        };
        t.put(name, out);
    }
}

/// The syntax children of a node (ts.forEachChild with its node arrays), in order, with their property names.
pub fn fields(node: P<Node>) -> Out {
    let mut v: Out = Vec::new();
    let out = &mut v;
    match node.kind() {
        Kind::SourceFile => {
            let n = node.as_source_file();
            n.statements.put("statements", out);
            n.end_of_file_token.put("endOfFileToken", out);
        }
        Kind::QualifiedName => {
            let n = node.as_qualified_name();
            n.left().put("left", out);
            n.right().put("right", out);
        }
        Kind::ComputedPropertyName => {
            let n = node.as_computed_property_name();
            n.expression().put("expression", out);
        }
        Kind::Decorator => {
            let n = node.as_decorator();
            n.expression().put("expression", out);
        }
        Kind::IfStatement => {
            let n = node.as_if_statement();
            n.expression().put("expression", out);
            n.then_statement().put("thenStatement", out);
            n.else_statement().put("elseStatement", out);
        }
        Kind::DoStatement => {
            let n = node.as_do_statement();
            n.statement().put("statement", out);
            n.expression().put("expression", out);
        }
        Kind::WhileStatement => {
            let n = node.as_while_statement();
            n.expression().put("expression", out);
            n.statement().put("statement", out);
        }
        Kind::ForStatement => {
            let n = node.as_for_statement();
            n.initializer().put("initializer", out);
            n.condition().put("condition", out);
            n.incrementor().put("incrementor", out);
            n.statement().put("statement", out);
        }
        Kind::ForInStatement | Kind::ForOfStatement => {
            let n = node.as_for_in_or_of_statement();
            n.await_modifier().put("awaitModifier", out);
            n.initializer().put("initializer", out);
            n.expression().put("expression", out);
            n.statement().put("statement", out);
        }
        Kind::BreakStatement => {
            let n = node.as_break_statement();
            n.label().put("label", out);
        }
        Kind::ContinueStatement => {
            let n = node.as_continue_statement();
            n.label().put("label", out);
        }
        Kind::ReturnStatement => {
            let n = node.as_return_statement();
            n.expression().put("expression", out);
        }
        Kind::WithStatement => {
            let n = node.as_with_statement();
            n.expression().put("expression", out);
            n.statement().put("statement", out);
        }
        Kind::SwitchStatement => {
            let n = node.as_switch_statement();
            n.expression().put("expression", out);
            n.case_block().put("caseBlock", out);
        }
        Kind::CaseBlock => {
            let n = node.as_case_block();
            n.clauses().put("clauses", out);
        }
        Kind::CaseClause => {
            let n = node.as_case_clause();
            n.expression().put("expression", out);
            n.statements().put("statements", out);
        }
        Kind::DefaultClause => {
            let n = node.as_default_clause();
            n.statements().put("statements", out);
        }
        Kind::ThrowStatement => {
            let n = node.as_throw_statement();
            n.expression().put("expression", out);
        }
        Kind::TryStatement => {
            let n = node.as_try_statement();
            n.try_block().put("tryBlock", out);
            n.catch_clause().put("catchClause", out);
            n.finally_block().put("finallyBlock", out);
        }
        Kind::CatchClause => {
            let n = node.as_catch_clause();
            n.variable_declaration().put("variableDeclaration", out);
            n.block().put("block", out);
        }
        Kind::LabeledStatement => {
            let n = node.as_labeled_statement();
            n.label().put("label", out);
            n.statement().put("statement", out);
        }
        Kind::ExpressionStatement => {
            let n = node.as_expression_statement();
            n.expression().put("expression", out);
        }
        Kind::Block => {
            let n = node.as_block();
            n.statements().put("statements", out);
        }
        Kind::VariableStatement => {
            let n = node.as_variable_statement();
            mods(out, n.modifiers());
            n.declaration_list().put("declarationList", out);
        }
        Kind::VariableDeclaration => {
            let n = node.as_variable_declaration();
            n.name().put("name", out);
            n.exclamation_token().put("exclamationToken", out);
            n.type_().put("type", out);
            n.initializer().put("initializer", out);
        }
        Kind::VariableDeclarationList => {
            let n = node.as_variable_declaration_list();
            n.declarations().put("declarations", out);
        }
        Kind::ObjectBindingPattern | Kind::ArrayBindingPattern => {
            let n = node.as_binding_pattern();
            n.elements().put("elements", out);
        }
        Kind::Parameter => {
            let n = node.as_parameter_declaration();
            mods(out, n.modifiers());
            n.dot_dot_dot_token().put("dotDotDotToken", out);
            n.name().put("name", out);
            n.question_token().put("questionToken", out);
            n.type_().put("type", out);
            n.initializer().put("initializer", out);
        }
        Kind::BindingElement => {
            let n = node.as_binding_element();
            n.dot_dot_dot_token().put("dotDotDotToken", out);
            n.property_name().put("propertyName", out);
            n.name().put("name", out);
            n.initializer().put("initializer", out);
        }
        Kind::MissingDeclaration => {
            let n = node.as_missing_declaration();
            mods(out, n.modifiers());
        }
        Kind::FunctionDeclaration => {
            let n = node.as_function_declaration();
            mods(out, n.modifiers());
            n.asterisk_token().put("asteriskToken", out);
            n.name().put("name", out);
            n.type_parameters().put("typeParameters", out);
            n.parameters().put("parameters", out);
            n.type_().put("type", out);
            n.body().put("body", out);
        }
        Kind::ClassDeclaration => {
            let n = node.as_class_declaration();
            mods(out, n.modifiers());
            n.name().put("name", out);
            n.type_parameters().put("typeParameters", out);
            n.heritage_clauses().put("heritageClauses", out);
            n.members().put("members", out);
        }
        Kind::ClassExpression => {
            let n = node.as_class_expression();
            mods(out, n.modifiers());
            n.name().put("name", out);
            n.type_parameters().put("typeParameters", out);
            n.heritage_clauses().put("heritageClauses", out);
            n.members().put("members", out);
        }
        Kind::HeritageClause => {
            let n = node.as_heritage_clause();
            n.types().put("types", out);
        }
        Kind::InterfaceDeclaration => {
            let n = node.as_interface_declaration();
            mods(out, n.modifiers());
            n.name().put("name", out);
            n.type_parameters().put("typeParameters", out);
            n.heritage_clauses().put("heritageClauses", out);
            n.members().put("members", out);
        }
        Kind::TypeAliasDeclaration | Kind::JSTypeAliasDeclaration => {
            let n = node.as_type_alias_declaration();
            mods(out, n.modifiers());
            n.name().put("name", out);
            n.type_parameters().put("typeParameters", out);
            n.type_().put("type", out);
        }
        Kind::EnumMember => {
            let n = node.as_enum_member();
            n.name().put("name", out);
            n.initializer().put("initializer", out);
        }
        Kind::EnumDeclaration => {
            let n = node.as_enum_declaration();
            mods(out, n.modifiers());
            n.name().put("name", out);
            n.members().put("members", out);
        }
        Kind::ModuleBlock => {
            let n = node.as_module_block();
            n.statements().put("statements", out);
        }
        Kind::ImportDeclaration | Kind::JSImportDeclaration => {
            let n = node.as_import_declaration();
            mods(out, n.modifiers());
            n.import_clause().put("importClause", out);
            n.module_specifier().put("moduleSpecifier", out);
            n.attributes().put("attributes", out);
        }
        Kind::ExternalModuleReference => {
            let n = node.as_external_module_reference();
            n.expression().put("expression", out);
        }
        Kind::NamespaceImport => {
            let n = node.as_namespace_import();
            n.name().put("name", out);
        }
        Kind::NamedImports => {
            let n = node.as_named_imports();
            n.elements().put("elements", out);
        }
        Kind::ExportAssignment => {
            let n = node.as_export_assignment();
            mods(out, n.modifiers());
            n.type_().put("type", out);
            n.expression().put("expression", out);
        }
        Kind::NamespaceExportDeclaration => {
            let n = node.as_namespace_export_declaration();
            mods(out, n.modifiers());
            n.name().put("name", out);
        }
        Kind::NamespaceExport => {
            let n = node.as_namespace_export();
            n.name().put("name", out);
        }
        Kind::NamedExports => {
            let n = node.as_named_exports();
            n.elements().put("elements", out);
        }
        Kind::ExportSpecifier => {
            let n = node.as_export_specifier();
            n.property_name().put("propertyName", out);
            n.name().put("name", out);
        }
        Kind::CallSignature => {
            let n = node.as_call_signature_declaration();
            n.type_parameters().put("typeParameters", out);
            n.parameters().put("parameters", out);
            n.type_().put("type", out);
        }
        Kind::ConstructSignature => {
            let n = node.as_construct_signature_declaration();
            n.type_parameters().put("typeParameters", out);
            n.parameters().put("parameters", out);
            n.type_().put("type", out);
        }
        Kind::Constructor => {
            let n = node.as_constructor_declaration();
            mods(out, n.modifiers());
            n.type_parameters().put("typeParameters", out);
            n.parameters().put("parameters", out);
            n.type_().put("type", out);
            n.body().put("body", out);
        }
        Kind::GetAccessor => {
            let n = node.as_get_accessor_declaration();
            mods(out, n.modifiers());
            n.name().put("name", out);
            n.type_parameters().put("typeParameters", out);
            n.parameters().put("parameters", out);
            n.type_().put("type", out);
            n.body().put("body", out);
        }
        Kind::SetAccessor => {
            let n = node.as_set_accessor_declaration();
            mods(out, n.modifiers());
            n.name().put("name", out);
            n.type_parameters().put("typeParameters", out);
            n.parameters().put("parameters", out);
            n.type_().put("type", out);
            n.body().put("body", out);
        }
        Kind::IndexSignature => {
            let n = node.as_index_signature_declaration();
            mods(out, n.modifiers());
            n.parameters().put("parameters", out);
            n.type_().put("type", out);
        }
        Kind::MethodSignature => {
            let n = node.as_method_signature_declaration();
            mods(out, n.modifiers());
            n.name().put("name", out);
            postfix(n.postfix_token(), out);
            n.type_parameters().put("typeParameters", out);
            n.parameters().put("parameters", out);
            n.type_().put("type", out);
        }
        Kind::MethodDeclaration => {
            let n = node.as_method_declaration();
            mods(out, n.modifiers());
            n.asterisk_token().put("asteriskToken", out);
            n.name().put("name", out);
            postfix(n.postfix_token(), out);
            n.type_parameters().put("typeParameters", out);
            n.parameters().put("parameters", out);
            n.type_().put("type", out);
            n.body().put("body", out);
        }
        Kind::PropertySignature => {
            let n = node.as_property_signature_declaration();
            mods(out, n.modifiers());
            n.name().put("name", out);
            postfix(n.postfix_token(), out);
            n.type_().put("type", out);
            n.initializer().put("initializer", out);
        }
        Kind::PropertyDeclaration => {
            let n = node.as_property_declaration();
            mods(out, n.modifiers());
            n.name().put("name", out);
            postfix(n.postfix_token(), out);
            n.type_().put("type", out);
            n.initializer().put("initializer", out);
        }
        Kind::ClassStaticBlockDeclaration => {
            let n = node.as_class_static_block_declaration();
            mods(out, n.modifiers());
            n.body().put("body", out);
        }
        Kind::BinaryExpression => {
            let n = node.as_binary_expression();
            mods(out, n.modifiers());
            n.left().put("left", out);
            n.type_().put("type", out);
            n.operator_token().put("operatorToken", out);
            n.right().put("right", out);
        }
        Kind::PrefixUnaryExpression => {
            let n = node.as_prefix_unary_expression();
            n.operand().put("operand", out);
        }
        Kind::PostfixUnaryExpression => {
            let n = node.as_postfix_unary_expression();
            n.operand().put("operand", out);
        }
        Kind::YieldExpression => {
            let n = node.as_yield_expression();
            n.asterisk_token().put("asteriskToken", out);
            n.expression().put("expression", out);
        }
        Kind::ArrowFunction => {
            let n = node.as_arrow_function();
            mods(out, n.modifiers());
            n.type_parameters().put("typeParameters", out);
            n.parameters().put("parameters", out);
            n.type_().put("type", out);
            n.equals_greater_than_token()
                .put("equalsGreaterThanToken", out);
            n.body().put("body", out);
        }
        Kind::FunctionExpression => {
            let n = node.as_function_expression();
            mods(out, n.modifiers());
            n.asterisk_token().put("asteriskToken", out);
            n.name().put("name", out);
            n.type_parameters().put("typeParameters", out);
            n.parameters().put("parameters", out);
            n.type_().put("type", out);
            n.body().put("body", out);
        }
        Kind::AsExpression => {
            let n = node.as_as_expression();
            n.expression().put("expression", out);
            n.type_().put("type", out);
        }
        Kind::SatisfiesExpression => {
            let n = node.as_satisfies_expression();
            n.expression().put("expression", out);
            n.type_().put("type", out);
        }
        Kind::ConditionalExpression => {
            let n = node.as_conditional_expression();
            n.condition().put("condition", out);
            n.question_token().put("questionToken", out);
            n.when_true().put("whenTrue", out);
            n.colon_token().put("colonToken", out);
            n.when_false().put("whenFalse", out);
        }
        Kind::PropertyAccessExpression => {
            let n = node.as_property_access_expression();
            n.expression().put("expression", out);
            n.question_dot_token().put("questionDotToken", out);
            n.name().put("name", out);
        }
        Kind::ElementAccessExpression => {
            let n = node.as_element_access_expression();
            n.expression().put("expression", out);
            n.question_dot_token().put("questionDotToken", out);
            n.argument_expression().put("argumentExpression", out);
        }
        Kind::CallExpression => {
            let n = node.as_call_expression();
            n.expression().put("expression", out);
            n.question_dot_token().put("questionDotToken", out);
            n.type_arguments().put("typeArguments", out);
            n.arguments().put("arguments", out);
        }
        Kind::NewExpression => {
            let n = node.as_new_expression();
            n.expression().put("expression", out);
            n.type_arguments().put("typeArguments", out);
            n.arguments().put("arguments", out);
        }
        Kind::MetaProperty => {
            let n = node.as_meta_property();
            n.name().put("name", out);
        }
        Kind::NonNullExpression => {
            let n = node.as_non_null_expression();
            n.expression().put("expression", out);
        }
        Kind::SpreadElement => {
            let n = node.as_spread_element();
            n.expression().put("expression", out);
        }
        Kind::TemplateExpression => {
            let n = node.as_template_expression();
            n.head().put("head", out);
            n.template_spans().put("templateSpans", out);
        }
        Kind::TemplateSpan => {
            let n = node.as_template_span();
            n.expression().put("expression", out);
            n.literal().put("literal", out);
        }
        Kind::TaggedTemplateExpression => {
            let n = node.as_tagged_template_expression();
            n.tag().put("tag", out);
            n.question_dot_token().put("questionDotToken", out);
            n.type_arguments().put("typeArguments", out);
            n.template().put("template", out);
        }
        Kind::ParenthesizedExpression => {
            let n = node.as_parenthesized_expression();
            n.expression().put("expression", out);
        }
        Kind::ArrayLiteralExpression => {
            let n = node.as_array_literal_expression();
            n.elements().put("elements", out);
        }
        Kind::ObjectLiteralExpression => {
            let n = node.as_object_literal_expression();
            n.properties().put("properties", out);
        }
        Kind::SpreadAssignment => {
            let n = node.as_spread_assignment();
            n.expression().put("expression", out);
        }
        Kind::PropertyAssignment => {
            let n = node.as_property_assignment();
            mods(out, n.modifiers());
            n.name().put("name", out);
            postfix(n.postfix_token(), out);
            n.type_().put("type", out);
            n.initializer().put("initializer", out);
        }
        Kind::ShorthandPropertyAssignment => {
            let n = node.as_shorthand_property_assignment();
            mods(out, n.modifiers());
            n.name().put("name", out);
            postfix(n.postfix_token(), out);
            n.type_().put("type", out);
            n.equals_token().put("equalsToken", out);
            n.object_assignment_initializer()
                .put("objectAssignmentInitializer", out);
        }
        Kind::DeleteExpression => {
            let n = node.as_delete_expression();
            n.expression().put("expression", out);
        }
        Kind::TypeOfExpression => {
            let n = node.as_type_of_expression();
            n.expression().put("expression", out);
        }
        Kind::VoidExpression => {
            let n = node.as_void_expression();
            n.expression().put("expression", out);
        }
        Kind::AwaitExpression => {
            let n = node.as_await_expression();
            n.expression().put("expression", out);
        }
        Kind::TypeAssertionExpression => {
            let n = node.as_type_assertion();
            n.type_().put("type", out);
            n.expression().put("expression", out);
        }
        Kind::UnionType => {
            let n = node.as_union_type_node();
            n.types().put("types", out);
        }
        Kind::IntersectionType => {
            let n = node.as_intersection_type_node();
            n.types().put("types", out);
        }
        Kind::ConditionalType => {
            let n = node.as_conditional_type_node();
            n.check_type().put("checkType", out);
            n.extends_type().put("extendsType", out);
            n.true_type().put("trueType", out);
            n.false_type().put("falseType", out);
        }
        Kind::TypeOperator => {
            let n = node.as_type_operator_node();
            n.type_().put("type", out);
        }
        Kind::InferType => {
            let n = node.as_infer_type_node();
            n.type_parameter().put("typeParameter", out);
        }
        Kind::ArrayType => {
            let n = node.as_array_type_node();
            n.element_type().put("elementType", out);
        }
        Kind::IndexedAccessType => {
            let n = node.as_indexed_access_type_node();
            n.object_type().put("objectType", out);
            n.index_type().put("indexType", out);
        }
        Kind::TypeReference => {
            let n = node.as_type_reference_node();
            n.type_name().put("typeName", out);
            n.type_arguments().put("typeArguments", out);
        }
        Kind::ExpressionWithTypeArguments => {
            let n = node.as_expression_with_type_arguments();
            n.expression().put("expression", out);
            n.type_arguments().put("typeArguments", out);
        }
        Kind::LiteralType => {
            let n = node.as_literal_type_node();
            n.literal().put("literal", out);
        }
        Kind::TypePredicate => {
            let n = node.as_type_predicate_node();
            n.asserts_modifier().put("assertsModifier", out);
            n.parameter_name().put("parameterName", out);
            n.type_().put("type", out);
        }
        Kind::ImportAttribute => {
            let n = node.as_import_attribute();
            n.name().put("name", out);
            n.value().put("value", out);
        }
        Kind::ImportAttributes => {
            let n = node.as_import_attributes();
            n.attributes().put("attributes", out);
        }
        Kind::TypeQuery => {
            let n = node.as_type_query_node();
            n.expr_name().put("exprName", out);
            n.type_arguments().put("typeArguments", out);
        }
        Kind::MappedType => {
            let n = node.as_mapped_type_node();
            n.readonly_token().put("readonlyToken", out);
            n.type_parameter().put("typeParameter", out);
            n.name_type().put("nameType", out);
            n.question_token().put("questionToken", out);
            n.type_().put("type", out);
            n.members().put("members", out);
        }
        Kind::TypeLiteral => {
            let n = node.as_type_literal_node();
            n.members().put("members", out);
        }
        Kind::TupleType => {
            let n = node.as_tuple_type_node();
            n.elements().put("elements", out);
        }
        Kind::NamedTupleMember => {
            let n = node.as_named_tuple_member();
            n.dot_dot_dot_token().put("dotDotDotToken", out);
            n.name().put("name", out);
            n.question_token().put("questionToken", out);
            n.type_().put("type", out);
        }
        Kind::OptionalType => {
            let n = node.as_optional_type_node();
            n.type_().put("type", out);
        }
        Kind::RestType => {
            let n = node.as_rest_type_node();
            n.type_().put("type", out);
        }
        Kind::ParenthesizedType => {
            let n = node.as_parenthesized_type_node();
            n.type_().put("type", out);
        }
        Kind::FunctionType => {
            let n = node.as_function_type_node();
            n.type_parameters().put("typeParameters", out);
            n.parameters().put("parameters", out);
            n.type_().put("type", out);
        }
        Kind::ConstructorType => {
            let n = node.as_constructor_type_node();
            mods(out, n.modifiers());
            n.type_parameters().put("typeParameters", out);
            n.parameters().put("parameters", out);
            n.type_().put("type", out);
        }
        Kind::TemplateLiteralType => {
            let n = node.as_template_literal_type_node();
            n.head().put("head", out);
            n.template_spans().put("templateSpans", out);
        }
        Kind::TemplateLiteralTypeSpan => {
            let n = node.as_template_literal_type_span();
            n.type_().put("type", out);
            n.literal().put("literal", out);
        }
        Kind::SyntheticExpression => {
            let n = node.as_synthetic_expression();
            n.tuple_name_source().put("tupleNameSource", out);
        }
        Kind::PartiallyEmittedExpression => {
            let n = node.as_partially_emitted_expression();
            n.expression().put("expression", out);
        }
        Kind::JsxElement => {
            let n = node.as_jsx_element();
            n.opening_element().put("openingElement", out);
            n.children().put("children", out);
            n.closing_element().put("closingElement", out);
        }
        Kind::JsxAttributes => {
            let n = node.as_jsx_attributes();
            n.properties().put("properties", out);
        }
        Kind::JsxNamespacedName => {
            let n = node.as_jsx_namespaced_name();
            n.namespace().put("namespace", out);
            n.name().put("name", out);
        }
        Kind::JsxOpeningElement => {
            let n = node.as_jsx_opening_element();
            n.tag_name().put("tagName", out);
            n.type_arguments().put("typeArguments", out);
            n.attributes().put("attributes", out);
        }
        Kind::JsxSelfClosingElement => {
            let n = node.as_jsx_self_closing_element();
            n.tag_name().put("tagName", out);
            n.type_arguments().put("typeArguments", out);
            n.attributes().put("attributes", out);
        }
        Kind::JsxFragment => {
            let n = node.as_jsx_fragment();
            n.opening_fragment().put("openingFragment", out);
            n.children().put("children", out);
            n.closing_fragment().put("closingFragment", out);
        }
        Kind::JsxAttribute => {
            let n = node.as_jsx_attribute();
            n.name().put("name", out);
            n.initializer().put("initializer", out);
        }
        Kind::JsxSpreadAttribute => {
            let n = node.as_jsx_spread_attribute();
            n.expression().put("expression", out);
        }
        Kind::JsxClosingElement => {
            let n = node.as_jsx_closing_element();
            n.tag_name().put("tagName", out);
        }
        Kind::JsxExpression => {
            let n = node.as_jsx_expression();
            n.dot_dot_dot_token().put("dotDotDotToken", out);
            n.expression().put("expression", out);
        }
        Kind::ModuleDeclaration => {
            let n = node.as_module_declaration();
            mods(out, n.modifiers());
            n.name().put("name", out);
            n.attributes().put("attributes", out);
            n.body().put("body", out);
        }
        Kind::ImportEqualsDeclaration => {
            let n = node.as_import_equals_declaration();
            mods(out, n.modifiers());
            n.name().put("name", out);
            n.module_reference().put("moduleReference", out);
        }
        Kind::ExportDeclaration => {
            let n = node.as_export_declaration();
            mods(out, n.modifiers());
            n.export_clause().put("exportClause", out);
            n.module_specifier().put("moduleSpecifier", out);
            n.attributes().put("attributes", out);
        }
        Kind::ImportType => {
            let n = node.as_import_type_node();
            n.argument().put("argument", out);
            n.attributes().put("attributes", out);
            n.qualifier().put("qualifier", out);
            n.type_arguments().put("typeArguments", out);
        }
        Kind::ImportClause => {
            let n = node.as_import_clause();
            n.name().put("name", out);
            n.named_bindings().put("namedBindings", out);
        }
        Kind::ImportSpecifier => {
            let n = node.as_import_specifier();
            n.property_name().put("propertyName", out);
            n.name().put("name", out);
        }
        Kind::TypeParameter => {
            let n = node.as_type_parameter_declaration();
            mods(out, n.modifiers());
            n.name().put("name", out);
            n.constraint().put("constraint", out);
            n.expression().put("expression", out);
            n.default_type().put("default", out);
        }
        Kind::SyntheticReferenceExpression => {
            let n = node.as_synthetic_reference_expression();
            n.expression().put("expression", out);
            n.this_arg().put("thisArg", out);
        }
        _ => {}
    }
    v
}
