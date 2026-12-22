//! The measurer of the tree-sitter languages (Go and every other syntax language): one walk of a file's tree, with
//! each grammar's node kinds mapped to the roles the metric policy counts and the few decisions a grammar needs
//! (default arms, bodies, labels) beside them. The policy is the one of the TS/JS walker: a decision adds one to
//! cyclomatic; a structure adds one plus its nesting to cognitive; an else-if or else adds one; a run of like
//! short-circuit operators adds one; a jump to a label adds one.

use super::{Metrics, Walker};
use crate::lang::tree::{self, Node};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    /// A function: a symbol is measured on its own, any other is part of the function around it, one level deeper.
    Function,
    /// if, unless, a modifier if: a decision and a structure, its else-if and else parts read with it.
    If,
    /// Swift guard, Rust let-else: a decision and a structure whose else is part of it.
    Guard,
    Loop,
    /// switch, match, when, case, select: a structure; its arms one level deeper.
    Switch,
    /// An arm: a decision unless it is the default one.
    Arm,
    Catch,
    Ternary,
    /// A decision that is no structure: a pattern guard, a comprehension clause, ??.
    Decision,
    /// A node with an operator: a short-circuit one is a decision in a run, ?? ?: ??= ||= &&= when a decision.
    Binary,
    Paren,
    /// goto.
    Jump,
    /// break or continue: one when it names a label.
    Labeled,
    /// Dart try: its handlers are "on T" and catch clauses beside their blocks.
    Try,
    /// An Elixir call: def, if, case and their kin are calls.
    Call,
    /// Comments: nothing in them counts.
    Skip,
    Other,
}

use Role::*;

/// Where a function symbol has its body.
#[derive(Clone, Copy)]
enum Bodied {
    /// Every definition has one (an empty one is a body).
    Always,
    /// The body field; without it the declaration has none.
    Field,
    /// A child of this kind.
    Child(&'static str),
    /// A do block or a do: keyword.
    Elixir,
}

struct Grammar {
    roles: &'static [(&'static str, Role)],
    /// Kinds of an if's else-if clause and else clause.
    else_ifs: &'static [&'static str],
    elses: &'static [&'static str],
    /// An else clause holds the if of an else-if itself (C++, Rust, PHP), not a block around it.
    else_wraps: bool,
    /// Kinds that are declarations without a body, and other kinds a function symbol starts at.
    signatures: &'static [&'static str],
    symbol_kinds: &'static [&'static str],
    bodied: Bodied,
    /// The arm is the default (else, _, *, default) one.
    default_arm: fn(&Node) -> bool,
    /// The arm has a guard of its own that no Decision node is (Rust).
    arm_guard: fn(&Node) -> bool,
    labeled: fn(&Node) -> bool,
    /// Which named child of a ternary without a condition field is the condition.
    ternary_condition: usize,
}

const LOGICAL: &[&str] = &["&&", "||", "and", "or"];
const DECISIONS: &[&str] = &["??", "?:", "??=", "||=", "&&=", "when"];

fn never(_: &Node) -> bool {
    false
}

fn text_is(n: Option<Node>, t: &str) -> bool {
    n.is_some_and(|n| n.text() == t)
}

fn has_kind(n: &Node, k: &str) -> bool {
    n.children().iter().any(|c| c.kind() == k)
}

/// break or continue naming a label (Go label_name, Java and Dart identifier: neither takes a value).
fn named_child_labeled(n: &Node) -> bool {
    n.named_children()
        .iter()
        .any(|c| matches!(c.kind(), "identifier" | "label_name"))
}

const GO: Grammar = Grammar {
    roles: &[
        ("function_declaration", Function),
        ("method_declaration", Function),
        ("func_literal", Function),
        ("if_statement", If),
        ("for_statement", Loop),
        ("expression_switch_statement", Switch),
        ("type_switch_statement", Switch),
        ("select_statement", Switch),
        ("expression_case", Arm),
        ("type_case", Arm),
        ("communication_case", Arm),
        ("default_case", Arm),
        ("binary_expression", Binary),
        ("parenthesized_expression", Paren),
        ("goto_statement", Jump),
        ("break_statement", Labeled),
        ("continue_statement", Labeled),
    ],
    else_ifs: &[],
    elses: &[],
    else_wraps: false,
    signatures: &["method_elem"],
    symbol_kinds: &[],
    bodied: Bodied::Field,
    default_arm: |n| n.kind() == "default_case",
    arm_guard: never,
    labeled: named_child_labeled,
    ternary_condition: 0,
};

const PYTHON: Grammar = Grammar {
    roles: &[
        ("function_definition", Function),
        ("lambda", Function),
        ("if_statement", If),
        ("conditional_expression", Ternary),
        ("for_statement", Loop),
        ("while_statement", Loop),
        ("match_statement", Switch),
        ("case_clause", Arm),
        ("except_clause", Catch),
        ("if_clause", Decision),
        ("for_in_clause", Decision),
        ("boolean_operator", Binary),
        ("parenthesized_expression", Paren),
    ],
    else_ifs: &["elif_clause"],
    elses: &["else_clause"],
    else_wraps: false,
    signatures: &[],
    symbol_kinds: &[],
    bodied: Bodied::Always,
    // case _: (a guard is a decision of its own)
    default_arm: |n| {
        let patterns: Vec<Node> = n
            .named_children()
            .into_iter()
            .filter(|c| c.kind() == "case_pattern")
            .collect();
        patterns.len() == 1 && patterns[0].text() == "_"
    },
    arm_guard: never,
    labeled: never,
    // a if c else b
    ternary_condition: 1,
};

const JAVA: Grammar = Grammar {
    roles: &[
        ("method_declaration", Function),
        ("constructor_declaration", Function),
        ("lambda_expression", Function),
        ("if_statement", If),
        ("ternary_expression", Ternary),
        ("for_statement", Loop),
        ("enhanced_for_statement", Loop),
        ("while_statement", Loop),
        ("do_statement", Loop),
        ("switch_expression", Switch),
        ("switch_block_statement_group", Arm),
        ("switch_rule", Arm),
        ("catch_clause", Catch),
        ("guard", Decision),
        ("binary_expression", Binary),
        ("parenthesized_expression", Paren),
        ("break_statement", Labeled),
        ("continue_statement", Labeled),
    ],
    else_ifs: &[],
    elses: &[],
    else_wraps: false,
    signatures: &[],
    symbol_kinds: &[],
    bodied: Bodied::Field,
    default_arm: |n| {
        n.named_children()
            .first()
            .is_some_and(|l| l.kind() == "switch_label" && l.text().starts_with("default"))
    },
    arm_guard: never,
    labeled: named_child_labeled,
    ternary_condition: 0,
};

const RUST: Grammar = Grammar {
    roles: &[
        ("function_item", Function),
        ("closure_expression", Function),
        ("if_expression", If),
        ("let_declaration", Guard),
        ("for_expression", Loop),
        ("while_expression", Loop),
        ("loop_expression", Loop),
        ("match_expression", Switch),
        ("match_arm", Arm),
        ("binary_expression", Binary),
        ("parenthesized_expression", Paren),
        ("break_expression", Labeled),
        ("continue_expression", Labeled),
    ],
    else_ifs: &[],
    elses: &["else_clause"],
    else_wraps: true,
    signatures: &["function_signature_item"],
    symbol_kinds: &[],
    bodied: Bodied::Field,
    // _ =>, with or without a guard (the guard is a decision of its own)
    default_arm: |n| {
        n.field("pattern")
            .is_some_and(|p| p.child(0).is_some_and(|c| c.kind() == "_"))
    },
    arm_guard: |n| {
        n.field("pattern")
            .is_some_and(|p| p.field("condition").is_some())
    },
    // break 'a, not break with a value
    labeled: |n| has_kind(n, "label"),
    ternary_condition: 0,
};

const RUBY: Grammar = Grammar {
    roles: &[
        ("method", Function),
        ("singleton_method", Function),
        // a lambda's body is a block or do block: the block is the function
        ("block", Function),
        ("do_block", Function),
        ("if", If),
        ("unless", If),
        ("if_modifier", If),
        ("unless_modifier", If),
        ("conditional", Ternary),
        ("while", Loop),
        ("until", Loop),
        ("for", Loop),
        ("while_modifier", Loop),
        ("until_modifier", Loop),
        ("case", Switch),
        ("case_match", Switch),
        ("when", Arm),
        ("in_clause", Arm),
        ("else", Arm),
        ("rescue", Catch),
        ("rescue_modifier", Catch),
        ("if_guard", Decision),
        ("unless_guard", Decision),
        ("binary", Binary),
        ("operator_assignment", Binary),
        ("parenthesized_statements", Paren),
    ],
    else_ifs: &["elsif"],
    elses: &["else"],
    else_wraps: false,
    signatures: &[],
    symbol_kinds: &[],
    bodied: Bodied::Always,
    default_arm: |n| {
        n.kind() == "else" || (n.kind() == "in_clause" && text_is(n.field("pattern"), "_"))
    },
    arm_guard: never,
    labeled: never,
    ternary_condition: 0,
};

const PHP: Grammar = Grammar {
    roles: &[
        ("function_definition", Function),
        ("method_declaration", Function),
        ("anonymous_function", Function),
        ("arrow_function", Function),
        ("if_statement", If),
        ("conditional_expression", Ternary),
        ("for_statement", Loop),
        ("foreach_statement", Loop),
        ("while_statement", Loop),
        ("do_statement", Loop),
        ("switch_statement", Switch),
        ("match_expression", Switch),
        ("case_statement", Arm),
        ("default_statement", Arm),
        ("match_conditional_expression", Arm),
        ("match_default_expression", Arm),
        ("catch_clause", Catch),
        ("binary_expression", Binary),
        ("augmented_assignment_expression", Binary),
        ("parenthesized_expression", Paren),
        ("goto_statement", Jump),
    ],
    else_ifs: &["else_if_clause"],
    elses: &["else_clause"],
    else_wraps: true,
    signatures: &[],
    symbol_kinds: &[],
    bodied: Bodied::Field,
    default_arm: |n| matches!(n.kind(), "default_statement" | "match_default_expression"),
    arm_guard: never,
    labeled: never,
    ternary_condition: 0,
};

const BASH: Grammar = Grammar {
    roles: &[
        ("function_definition", Function),
        ("if_statement", If),
        ("ternary_expression", Ternary),
        ("for_statement", Loop),
        ("c_style_for_statement", Loop),
        ("while_statement", Loop),
        ("case_statement", Switch),
        ("case_item", Arm),
        ("list", Binary),
        ("binary_expression", Binary),
    ],
    else_ifs: &["elif_clause"],
    elses: &["else_clause"],
    else_wraps: false,
    signatures: &[],
    symbol_kinds: &[],
    bodied: Bodied::Always,
    // *) only
    default_arm: |n| {
        let values = n.fields("value");
        !values.is_empty() && values.iter().all(|v| v.text() == "*")
    },
    arm_guard: never,
    labeled: never,
    ternary_condition: 0,
};

const LUA: Grammar = Grammar {
    roles: &[
        ("function_declaration", Function),
        ("function_definition", Function),
        ("if_statement", If),
        ("for_statement", Loop),
        ("while_statement", Loop),
        ("repeat_statement", Loop),
        ("binary_expression", Binary),
        ("parenthesized_expression", Paren),
        ("goto_statement", Jump),
    ],
    else_ifs: &["elseif_statement"],
    elses: &["else_statement"],
    else_wraps: false,
    signatures: &[],
    // M.f = function () end
    symbol_kinds: &["assignment_statement"],
    bodied: Bodied::Always,
    default_arm: never,
    arm_guard: never,
    labeled: never,
    ternary_condition: 0,
};

const SCALA: Grammar = Grammar {
    roles: &[
        ("function_definition", Function),
        ("lambda_expression", Function),
        ("if_expression", If),
        ("for_expression", Loop),
        ("while_expression", Loop),
        ("do_while_expression", Loop),
        ("match_expression", Switch),
        // catch { case e: E => }: a structure whose cases are the handlers
        ("catch_clause", Switch),
        ("case_clause", Arm),
        ("guard", Decision),
        ("infix_expression", Binary),
        ("parenthesized_expression", Paren),
    ],
    else_ifs: &[],
    elses: &[],
    else_wraps: false,
    signatures: &["function_declaration"],
    symbol_kinds: &[],
    bodied: Bodied::Field,
    // case _ => in a match; in a catch every case is a handler
    default_arm: |n| {
        n.field("pattern").is_some_and(|p| p.kind() == "wildcard")
            && !n
                .parent()
                .and_then(|b| b.parent())
                .is_some_and(|c| c.kind() == "catch_clause")
    },
    arm_guard: never,
    labeled: never,
    ternary_condition: 0,
};

const CPP: Grammar = Grammar {
    roles: &[
        ("function_definition", Function),
        ("lambda_expression", Function),
        ("if_statement", If),
        ("conditional_expression", Ternary),
        ("for_statement", Loop),
        ("for_range_loop", Loop),
        ("while_statement", Loop),
        ("do_statement", Loop),
        ("switch_statement", Switch),
        ("case_statement", Arm),
        ("catch_clause", Catch),
        ("seh_except_clause", Catch),
        ("binary_expression", Binary),
        ("parenthesized_expression", Paren),
        ("goto_statement", Jump),
    ],
    else_ifs: &[],
    elses: &["else_clause"],
    else_wraps: true,
    signatures: &[],
    symbol_kinds: &[],
    bodied: Bodied::Field,
    default_arm: |n| n.field("value").is_none(),
    arm_guard: never,
    labeled: never,
    ternary_condition: 0,
};

const CSHARP: Grammar = Grammar {
    roles: &[
        ("method_declaration", Function),
        ("constructor_declaration", Function),
        ("local_function_statement", Function),
        ("lambda_expression", Function),
        ("anonymous_method_expression", Function),
        ("if_statement", If),
        ("conditional_expression", Ternary),
        ("for_statement", Loop),
        ("foreach_statement", Loop),
        ("while_statement", Loop),
        ("do_statement", Loop),
        ("switch_statement", Switch),
        ("switch_expression", Switch),
        ("switch_section", Arm),
        ("switch_expression_arm", Arm),
        ("catch_clause", Catch),
        ("when_clause", Decision),
        ("catch_filter_clause", Decision),
        ("binary_expression", Binary),
        ("assignment_expression", Binary),
        ("parenthesized_expression", Paren),
        ("goto_statement", Jump),
    ],
    else_ifs: &[],
    elses: &[],
    else_wraps: false,
    signatures: &[],
    symbol_kinds: &[],
    bodied: Bodied::Field,
    // default: and the discard arm _ =>
    default_arm: |n| {
        if n.kind() == "switch_section" {
            n.children()
                .iter()
                .any(|c| !c.is_named() && c.kind() == "default")
        } else {
            n.named_children()
                .first()
                .is_some_and(|c| c.kind() == "discard")
        }
    },
    arm_guard: never,
    labeled: never,
    ternary_condition: 0,
};

const DART: Grammar = Grammar {
    roles: &[
        ("function_declaration", Function),
        ("method_declaration", Function),
        ("getter_declaration", Function),
        ("setter_declaration", Function),
        ("function_expression", Function),
        ("local_function_declaration", Function),
        ("if_statement", If),
        ("if_element", If),
        ("conditional_expression", Ternary),
        ("for_statement", Loop),
        ("for_element", Loop),
        ("while_statement", Loop),
        ("do_statement", Loop),
        ("switch_statement", Switch),
        ("switch_expression", Switch),
        ("switch_statement_case", Arm),
        ("switch_statement_default", Arm),
        ("switch_expression_case", Arm),
        ("try_statement", Try),
        ("logical_and_expression", Binary),
        ("logical_or_expression", Binary),
        ("if_null_expression", Binary),
        ("assignment_expression", Binary),
        ("parenthesized_expression", Paren),
        ("break_statement", Labeled),
        ("continue_statement", Labeled),
    ],
    else_ifs: &[],
    elses: &[],
    else_wraps: false,
    // an abstract member: (member_declaration (declaration (function_signature)))
    signatures: &["declaration"],
    symbol_kinds: &[],
    bodied: Bodied::Field,
    default_arm: |n| {
        n.kind() == "switch_statement_default"
            || (n.kind() == "switch_expression_case"
                && n.named_children().first().is_some_and(|p| p.text() == "_"))
    },
    arm_guard: never,
    labeled: named_child_labeled,
    ternary_condition: 0,
};

const KOTLIN: Grammar = Grammar {
    roles: &[
        ("function_declaration", Function),
        ("lambda_literal", Function),
        ("anonymous_function", Function),
        ("if_expression", If),
        ("for_statement", Loop),
        ("while_statement", Loop),
        ("do_while_statement", Loop),
        ("when_expression", Switch),
        ("when_entry", Arm),
        ("catch_block", Catch),
        ("binary_expression", Binary),
        ("parenthesized_expression", Paren),
        ("labeled_expression", Labeled),
    ],
    else_ifs: &[],
    elses: &[],
    else_wraps: false,
    signatures: &[],
    symbol_kinds: &[],
    bodied: Bodied::Child("function_body"),
    // else ->
    default_arm: |n| n.field("condition").is_none(),
    arm_guard: never,
    // break@outer, continue@outer
    labeled: |n| {
        n.named_children().first().is_some_and(|l| {
            l.kind() == "label" && matches!(l.text().as_str(), "break@" | "continue@")
        })
    },
    ternary_condition: 0,
};

const SWIFT: Grammar = Grammar {
    roles: &[
        ("function_declaration", Function),
        ("init_declaration", Function),
        ("lambda_literal", Function),
        ("if_statement", If),
        ("guard_statement", Guard),
        ("ternary_expression", Ternary),
        ("for_statement", Loop),
        ("while_statement", Loop),
        ("repeat_while_statement", Loop),
        ("switch_statement", Switch),
        ("switch_entry", Arm),
        ("catch_block", Catch),
        ("nil_coalescing_expression", Decision),
        ("conjunction_expression", Binary),
        ("disjunction_expression", Binary),
        ("control_transfer_statement", Labeled),
    ],
    else_ifs: &[],
    elses: &[],
    else_wraps: false,
    signatures: &["protocol_function_declaration"],
    symbol_kinds: &[],
    bodied: Bodied::Field,
    default_arm: |n| has_kind(n, "default_keyword"),
    arm_guard: never,
    // break outer, continue outer (return x also has a result)
    labeled: |n| {
        n.child(0)
            .is_some_and(|c| matches!(c.kind(), "break" | "continue"))
            && n.field("result").is_some()
    },
    ternary_condition: 0,
};

const ELIXIR: Grammar = Grammar {
    roles: &[
        ("call", Call),
        ("anonymous_function", Function),
        ("binary_operator", Binary),
    ],
    else_ifs: &[],
    elses: &[],
    else_wraps: false,
    signatures: &[],
    symbol_kinds: &["call"],
    bodied: Bodied::Elixir,
    // _ -> in case, true -> in cond
    default_arm: |n| {
        n.field("left")
            .is_some_and(|l| matches!(l.text().as_str(), "_" | "true"))
    },
    arm_guard: never,
    labeled: never,
    ternary_condition: 0,
};

fn grammar(language: &str) -> Option<&'static Grammar> {
    Some(match language {
        "go" => &GO,
        "python" => &PYTHON,
        "java" => &JAVA,
        "rust" => &RUST,
        "ruby" => &RUBY,
        "php" => &PHP,
        "bash" => &BASH,
        "lua" => &LUA,
        "scala" => &SCALA,
        "c" | "cpp" => &CPP,
        "csharp" => &CSHARP,
        "dart" => &DART,
        "kotlin" => &KOTLIN,
        "swift" => &SWIFT,
        "elixir" => &ELIXIR,
        _ => return None,
    })
}

/// Walks the parsed text of a file with the language's grammar; None when the language has none (the parser gives a
/// tree for any text).
pub fn walk(
    language: &str,
    text: &str,
    w: &mut Walker,
    each: &mut dyn FnMut(&str, Vec<String>),
) -> Option<()> {
    let g = grammar(language)?;
    let t = tree::parse(language, text).ok()?;
    let lines = w.at.keys().map(|k| k.0).collect();
    let mut s = Syntax {
        w,
        g,
        lines,
        roles: Vec::new(),
    };
    s.visit(t.root(), 0);
    super::bodies::syntax(language, t.root(), &w.functions, each);
    Some(())
}

/// True when every parse error under the node sits inside one bracketed pair, (..) or [..], whose tokens the walk still
/// visits as an expression: the structure around it is what the text says (e.g. Go 1.26 new(expr) in an argument list).
/// An error anywhere else, or a missing token, can hide a branch or a loop.
fn errors_confined(n: Node) -> bool {
    if n.is_missing() {
        return false;
    }
    if n.kind() == "ERROR" {
        let Some(p) = n.parent() else { return false };
        let ends = (p.child(0), p.child(p.child_count().saturating_sub(1)));
        return matches!(ends, (Some(a), Some(b)) if matches!((a.kind(), b.kind()), ("(", ")") | ("[", "]")) && !b.is_missing());
    }
    n.children()
        .into_iter()
        .filter(|c| c.has_error())
        .all(errors_confined)
}

struct Syntax<'w, 'a> {
    w: &'w mut Walker<'a>,
    g: &'static Grammar,
    /// Lines a function symbol starts on.
    lines: std::collections::HashSet<i64>,
    /// The role of each node kind, by kind id, read from the grammar once.
    roles: Vec<Option<Role>>,
}

impl Syntax<'_, '_> {
    fn role(&mut self, n: &Node) -> Role {
        let id = n.kind_id() as usize;
        if id >= self.roles.len() {
            self.roles.resize(id + 1, None);
        }
        *self.roles[id].get_or_insert_with(|| {
            let k = n.kind();
            if !n.is_named() {
                Other
            } else if k.contains("comment") {
                Skip
            } else {
                self.g
                    .roles
                    .iter()
                    .find(|(kind, _)| *kind == k)
                    .map_or(Other, |(_, r)| *r)
            }
        })
    }

    /// The operator of a node with one, and its child index, when it is short-circuit or a decision.
    fn op(&self, n: &Node) -> Option<(usize, &'static str)> {
        for i in 0..n.child_count() {
            let c = n.child(i)?;
            let field = n.field_name_for_child(i);
            if !matches!(field, Some("operator" | "op")) && c.is_named() {
                continue;
            }
            let k = c.kind();
            // Scala operators are named identifiers
            let k = if k == "operator_identifier" {
                match c.text().as_str() {
                    "&&" => "&&",
                    "||" => "||",
                    _ => return None,
                }
            } else {
                k
            };
            if LOGICAL.contains(&k) || DECISIONS.contains(&k) {
                return Some((i, k));
            }
            if field.is_some() {
                return None;
            }
        }
        None
    }

    fn logical(&mut self, n: &Node) -> Option<usize> {
        if self.role(n) != Binary {
            return None;
        }
        self.op(n)
            .filter(|(_, k)| LOGICAL.contains(k))
            .map(|(i, _)| i)
    }

    /// The operators of a short-circuit chain in source order, through parentheses.
    fn ops(&mut self, n: Node, out: &mut Vec<&'static str>) {
        if self.role(&n) == Paren {
            for c in n.named_children() {
                self.ops(c, out);
            }
        } else if let Some(at) = self.logical(&n) {
            for i in 0..n.child_count() {
                let Some(c) = n.child(i) else { continue };
                if i == at {
                    out.push(self.op(&n).map_or("", |(_, k)| k));
                } else if c.is_named() {
                    self.ops(c, out);
                }
            }
        }
    }

    /// The node whose children are a function symbol's body, None for a declaration without one.
    fn body<'t>(&self, n: Node<'t>) -> Option<Node<'t>> {
        if self.g.signatures.contains(&n.kind()) {
            return None;
        }
        if n.kind() == "assignment_statement" {
            // Lua M.f = function () end: the function it assigns
            return n
                .named_children()
                .into_iter()
                .filter(|c| c.kind() == "expression_list")
                .flat_map(|l| l.named_children())
                .find(|c| c.kind() == "function_definition");
        }
        let has = match self.g.bodied {
            Bodied::Always => true,
            Bodied::Field => n.field("body").is_some(),
            Bodied::Child(k) => has_kind(&n, k),
            Bodied::Elixir => n.named_children().iter().any(|c| {
                c.kind() == "do_block"
                    || (c.kind() == "arguments"
                        && c.named_children().iter().any(|k| {
                            k.kind() == "keywords"
                                && k.named_children().iter().any(|p| {
                                    p.field("key")
                                        .is_some_and(|key| key.text().starts_with("do:"))
                                })
                        }))
            }),
        };
        has.then_some(n)
    }

    /// Measures the function symbol starting at n, if one does; true when n was one.
    fn symbol(&mut self, n: Node) -> bool {
        let p = n.start_pos();
        let line = p.row as i64 + 1;
        if !self.lines.contains(&line) {
            return false;
        }
        let k = n.kind();
        let candidate = self.role(&n) == Function
            || self.g.signatures.contains(&k)
            || self.g.symbol_kinds.contains(&k);
        if !candidate {
            return false;
        }
        let Some(id) = self.w.at.remove(&(line, p.column as i64 + 1)) else {
            return false;
        };
        let Some(body) = self.body(n) else {
            self.w.bodyless += 1;
            return true;
        };
        self.w.has_body(id, n.start(), n.end());
        self.w.stack.push(Metrics::function());
        for c in body.children() {
            self.visit(c, 0);
        }
        let m = self.w.stack.pop().expect("pushed above");
        if n.has_error() && !errors_confined(n) {
            self.w.unparsed.push(id.to_string());
        } else {
            self.w.out.insert(id.to_string(), m);
        }
        true
    }

    fn children(&mut self, n: Node, nesting: u32) {
        for c in n.children() {
            self.visit(c, nesting);
        }
    }

    fn visit(&mut self, n: Node, nesting: u32) {
        let chained = std::mem::take(&mut self.w.chained);
        if !n.is_named() || self.symbol(n) {
            return;
        }
        match self.role(&n) {
            Skip => {}
            Function => self.children(n, nesting + 1),
            If => self.branch(n, nesting, false),
            // a Rust let without else
            Guard if n.kind() == "let_declaration" && n.field("alternative").is_none() => {
                self.children(n, nesting)
            }
            Guard => {
                self.w.m().cyclomatic += 1;
                self.w.m().structure(nesting, true);
                for i in 0..n.child_count() {
                    let Some(c) = n.child(i) else { continue };
                    let head = matches!(
                        n.field_name_for_child(i),
                        Some("condition" | "pattern" | "value" | "type")
                    );
                    self.visit(c, nesting + u32::from(!head));
                }
            }
            Loop => {
                self.w.m().cyclomatic += 1;
                self.w.m().structure(nesting, true);
                // the body field, else (Kotlin, Swift) the last named child without a field
                let fields: Vec<Option<&str>> = (0..n.child_count())
                    .map(|i| n.field_name_for_child(i))
                    .collect();
                let last = (!fields.contains(&Some("body")))
                    .then(|| {
                        (0..n.child_count()).rev().find(|&i| {
                            fields[i].is_none()
                                && n.child(i)
                                    .is_some_and(|c| c.is_named() && self.role(&c) != Skip)
                        })
                    })
                    .flatten();
                for (i, field) in fields.iter().enumerate() {
                    let Some(c) = n.child(i) else { continue };
                    let body = matches!(field, Some("body" | "alternative")) || Some(i) == last;
                    self.visit(c, nesting + u32::from(body));
                }
            }
            Switch => self.switch(n, nesting),
            Arm => {
                if !(self.g.default_arm)(&n) {
                    self.w.m().cyclomatic += 1;
                }
                if (self.g.arm_guard)(&n) {
                    self.w.m().cyclomatic += 1;
                }
                self.children(n, nesting);
            }
            Catch => {
                self.w.m().cyclomatic += 1;
                self.w.m().structure(nesting, true);
                self.children(n, nesting + 1);
            }
            Ternary => self.ternary(n, nesting),
            Decision => {
                self.w.m().cyclomatic += 1;
                self.children(n, nesting);
            }
            Binary => match self.op(&n) {
                Some((_, k)) if LOGICAL.contains(&k) => {
                    self.w.m().cyclomatic += 1;
                    if !chained {
                        let mut ops = Vec::new();
                        self.ops(n, &mut ops);
                        self.w.m().cognitive += Walker::runs(&ops);
                    }
                    for c in n.children() {
                        let r = self.role(&c);
                        self.w.chained = c.is_named() && matches!(r, Binary | Paren);
                        self.visit(c, nesting);
                    }
                }
                Some(_) => {
                    self.w.m().cyclomatic += 1;
                    self.children(n, nesting);
                }
                None => self.children(n, nesting),
            },
            Paren => {
                for c in n.children() {
                    self.w.chained = chained;
                    self.visit(c, nesting);
                }
            }
            Jump => self.w.m().cognitive += 1,
            Labeled => {
                if (self.g.labeled)(&n) {
                    self.w.m().cognitive += 1;
                }
                self.children(n, nesting);
            }
            Try => self.dart_try(n, nesting),
            Call => self.elixir_call(n, nesting),
            Other => self.children(n, nesting),
        }
    }

    /// An if with its else-if and else parts: the else-if adds one flat, the else one.
    fn branch(&mut self, n: Node, nesting: u32, else_if: bool) {
        self.w.m().cyclomatic += 1;
        self.w.m().structure(nesting, !else_if);
        let mut after_else = false;
        let mut else_if: Option<usize> = None;
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            let k = c.kind();
            let field = n.field_name_for_child(i);
            if c.is_named() && self.g.else_ifs.contains(&k) {
                self.branch(c, nesting, true);
                continue;
            }
            if c.is_named() && self.g.elses.contains(&k) {
                let inner: Vec<Node> = c
                    .named_children()
                    .into_iter()
                    .filter(|x| self.role(x) != Skip)
                    .collect();
                if self.g.else_wraps && inner.len() == 1 && self.role(&inner[0]) == If {
                    self.branch(inner[0], nesting, true);
                } else {
                    self.w.m().cognitive += 1;
                    self.children(c, nesting + 1);
                }
                continue;
            }
            // the else keyword of Kotlin and Swift: an if after it is an else-if, anything else (or nothing, for an
            // empty else) the else part
            if k == "else" && c.child_count() == 0 {
                let next = (i + 1..n.child_count())
                    .filter_map(|j| n.child(j))
                    .find(|x| x.is_named() && self.role(x) != Skip);
                match next {
                    Some(x) if self.role(&x) == If => else_if = Some(x.id()),
                    _ => {
                        self.w.m().cognitive += 1;
                        after_else = true;
                    }
                }
                continue;
            }
            if !c.is_named() || self.role(&c) == Skip {
                continue;
            }
            if else_if == Some(c.id()) || (field == Some("alternative") && self.role(&c) == If) {
                self.branch(c, nesting, true);
                continue;
            }
            if after_else || field == Some("alternative") {
                if !after_else {
                    self.w.m().cognitive += 1;
                }
                self.visit(c, nesting + 1);
                continue;
            }
            let head = matches!(field, Some("condition" | "initializer"));
            self.visit(c, nesting + u32::from(!head));
        }
    }

    fn switch(&mut self, n: Node, nesting: u32) {
        self.w.m().structure(nesting, true);
        for c in n.children() {
            if !c.is_named() {
                continue;
            }
            let arms =
                self.role(&c) == Arm || c.named_children().iter().any(|x| self.role(x) == Arm);
            self.visit(c, nesting + u32::from(arms));
        }
    }

    fn ternary(&mut self, n: Node, nesting: u32) {
        self.w.m().cyclomatic += 1;
        self.w.m().structure(nesting, true);
        let fields = (0..n.child_count()).any(|i| n.field_name_for_child(i) == Some("condition"));
        let mut named = 0;
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            if !c.is_named() || self.role(&c) == Skip {
                continue;
            }
            let condition = if fields {
                n.field_name_for_child(i) == Some("condition")
            } else {
                named == self.g.ternary_condition
            };
            named += 1;
            self.visit(c, nesting + u32::from(!condition));
        }
    }

    /// Dart try: each handler ("on T", "on T catch (e)", "catch (e)") is a decision and a structure, its block nested.
    fn dart_try(&mut self, n: Node, nesting: u32) {
        let mut handler = false;
        for c in n.children() {
            match c.kind() {
                "on" if !c.is_named() => {
                    self.w.m().cyclomatic += 1;
                    self.w.m().structure(nesting, true);
                    handler = true;
                }
                "catch_clause" => {
                    if !handler {
                        self.w.m().cyclomatic += 1;
                        self.w.m().structure(nesting, true);
                    }
                    handler = true;
                    self.visit(c, nesting + 1);
                }
                "block" if handler => {
                    handler = false;
                    self.visit(c, nesting + 1);
                }
                _ => self.visit(c, nesting),
            }
        }
    }

    /// Elixir: def and its kin are functions, if and unless branches, case cond receive try with structures whose
    /// clauses are arms, for a loop; any other call is code.
    fn elixir_call(&mut self, n: Node, nesting: u32) {
        let target = n.field("target").map(|t| t.text());
        match target.as_deref() {
            Some("def" | "defp" | "defmacro" | "defmacrop") => self.children(n, nesting + 1),
            Some("if" | "unless") => {
                self.w.m().cyclomatic += 1;
                self.w.m().structure(nesting, true);
                for c in n.named_children() {
                    match c.kind() {
                        "arguments" => {
                            for a in c.named_children() {
                                if a.kind() != "keywords" {
                                    self.visit(a, nesting);
                                    continue;
                                }
                                for p in a.named_children() {
                                    if p.field("key")
                                        .is_some_and(|k| k.text().starts_with("else:"))
                                    {
                                        self.w.m().cognitive += 1;
                                    }
                                    self.children(p, nesting + 1);
                                }
                            }
                        }
                        "do_block" => {
                            for d in c.children() {
                                if d.kind() == "else_block" {
                                    self.w.m().cognitive += 1;
                                }
                                self.visit(d, nesting + 1);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("case" | "cond" | "receive" | "try" | "with") => {
                self.w.m().structure(nesting, true);
                for c in n.named_children() {
                    match c.kind() {
                        "do_block" => {
                            for d in c.named_children() {
                                match d.kind() {
                                    "stab_clause" => self.elixir_arm(d, nesting + 1),
                                    "else_block" | "rescue_block" | "catch_block" => {
                                        for x in d.named_children() {
                                            if x.kind() == "stab_clause" {
                                                self.elixir_arm(x, nesting + 1);
                                            } else {
                                                self.visit(x, nesting + 1);
                                            }
                                        }
                                    }
                                    _ => self.visit(d, nesting + 1),
                                }
                            }
                        }
                        "identifier" => {}
                        _ => self.visit(c, nesting),
                    }
                }
            }
            Some("for") => {
                self.w.m().cyclomatic += 1;
                self.w.m().structure(nesting, true);
                for c in n.named_children() {
                    let body = c.kind() == "do_block";
                    self.visit(c, nesting + u32::from(body));
                }
            }
            _ => self.children(n, nesting),
        }
    }

    fn elixir_arm(&mut self, n: Node, nesting: u32) {
        if !(self.g.default_arm)(&n) {
            self.w.m().cyclomatic += 1;
        }
        self.children(n, nesting);
    }
}
