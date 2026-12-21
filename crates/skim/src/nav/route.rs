//! How explore and discover answer a query, decided from the query and the index alone (no model): its class (what the
//! text is) and the strategy that answers it, with why a more direct strategy did not apply. Answers carry it as
//! data.route {class, strategy, fallback?}.

use skim_core::js::Value;
use skim_core::output::packet::{Packet, obj};

/// What a query is, checked in this order: a target in a workspace file ("<file>:<name>", "<file>:<line>[-<end>]"), a
/// workspace file, a declared term, the name of a symbol; otherwise by its text alone: one identifier (letters, digits,
/// _ $ . and -), a literal (no whitespace, other punctuation) or natural language (words with whitespace and no code
/// punctuation). A discover --regex query is a regex.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Target,
    File,
    Term,
    Name,
    Identifier,
    Literal,
    Natural,
    Regex,
}

/// How a query is answered: one lookup (direct); a declared term's targets beside a search (term); the ranked search of
/// symbols (exact, prefix and substring names, then BM25 over their words, by graph rank), file paths and lines
/// (lexical); that search plus the repo map ranked by PageRank around the best matches (hybrid, explore only); a regex
/// over names and lines (regex); symbols also ranked by meaning, only with --embed (semantic).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Strategy {
    Direct,
    Term,
    Lexical,
    Hybrid,
    Regex,
    Semantic,
}

impl Class {
    pub fn name(self) -> &'static str {
        match self {
            Class::Target => "target",
            Class::File => "file",
            Class::Term => "term",
            Class::Name => "name",
            Class::Identifier => "identifier",
            Class::Literal => "literal",
            Class::Natural => "natural",
            Class::Regex => "regex",
        }
    }
}

impl Strategy {
    pub fn name(self) -> &'static str {
        match self {
            Strategy::Direct => "direct",
            Strategy::Term => "term",
            Strategy::Lexical => "lexical",
            Strategy::Hybrid => "hybrid",
            Strategy::Regex => "regex",
            Strategy::Semantic => "semantic",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub class: Class,
    pub strategy: Strategy,
    /// Why the class's direct strategy did not answer.
    pub fallback: Option<String>,
}

impl Route {
    pub fn new(class: Class, strategy: Strategy) -> Route {
        Route {
            class,
            strategy,
            fallback: None,
        }
    }

    pub fn fallback(self, why: impl Into<String>) -> Route {
        Route {
            fallback: Some(why.into()),
            ..self
        }
    }

    /// data.route of an answer.
    pub fn annotate(&self, packet: &mut Packet) {
        if let Value::Object(o) = &mut packet.data {
            let mut fields = vec![
                ("class", Value::str(self.class.name())),
                ("strategy", Value::str(self.strategy.name())),
            ];
            if let Some(f) = &self.fallback {
                fields.push(("fallback", Value::str(f.clone())));
            }
            o.insert("route".into(), obj(fields));
        }
    }
}

/// The class of a query that names no target, file, term or symbol, by its text alone.
pub fn text_class(query: &str) -> Class {
    if !query.contains(char::is_whitespace) {
        if query
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '.' | '-'))
        {
            Class::Identifier
        } else {
            Class::Literal
        }
    } else if query
        .chars()
        .any(|c| "(){}[]<>;=&|*+/\\`\"@#^~".contains(c))
    {
        Class::Literal
    } else {
        Class::Natural
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{ExploreDepth, ExploreOptions, Session, explore};
    use crate::slice::source::Compiler;
    use crate::tmpdir::TmpDir;

    #[test]
    fn text_classes_follow_the_characters_of_the_query() {
        for (q, c) in [
            ("lateFee", Class::Identifier),
            ("Order.total", Class::Identifier),
            ("tính_tồn_kho", Class::Identifier),
            ("foo(", Class::Literal),
            ("a->b", Class::Literal),
            ("if (days > 30)", Class::Literal),
            ("penalty for overdue payment", Class::Natural),
            ("what's the late fee, per day?", Class::Natural),
        ] {
            assert_eq!(text_class(q), c, "{q}");
        }
    }

    /// Only a symbol's own context loads the compiler: a file, the lines of an unindexed file and a search of names
    /// or descriptions are answered from the index and the text.
    #[test]
    fn only_a_symbol_context_loads_the_compiler() {
        let dir = TmpDir::canonical("route-loads");
        for (f, t) in [
            ("package.json", "{}\n"),
            (
                "README.md",
                "# fees\n\nlate fees grow with the days overdue\n",
            ),
            (
                "src/fees.ts",
                "export function lateFee(days: number): number {\n  if (days > 30) {\n    return 2500;\n  }\n  return 0;\n}\n\nexport function feeTable(): number[] {\n  return [lateFee(1)];\n}\n",
            ),
        ] {
            let p = std::path::Path::new(dir.str()).join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        }
        let mut s = Session::new(dir.str(), crate::store::open(dir.str()).unwrap()).unwrap();
        s.refresh().unwrap();
        let ask = |query: &str| {
            let compiler = Compiler::default();
            let p = explore(
                &s,
                &compiler,
                &ExploreOptions {
                    query: Some(query.into()),
                    scope: String::new(),
                    depth: ExploreDepth::Brief,
                    budget: ExploreDepth::Brief.budget(),
                },
            )
            .unwrap();
            let route = p.data.as_object().unwrap().get("route").unwrap();
            let strategy = route.as_object().unwrap().get("strategy").unwrap();
            (
                strategy.as_str().unwrap().to_string(),
                compiler.retained().0,
            )
        };
        assert_eq!(ask("src/fees.ts:lateFee"), ("direct".into(), 1));
        for (query, strategy) in [
            ("src/fees.ts", "direct"),
            ("README.md:3", "direct"),
            ("fee", "lexical"),
            ("days > 30", "lexical"),
            ("late fees overdue", "hybrid"),
        ] {
            assert_eq!(ask(query), (strategy.into(), 0), "{query}");
        }
    }
}
