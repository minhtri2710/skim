//! Slices: statement-level analysis, the call graph and its traversals (src/slice).

pub mod claims;
pub mod deps;
pub mod flow;
pub mod fold;
pub mod go_args;
pub mod graph;
pub mod query;
#[allow(clippy::module_inception)]
pub mod slice;
pub mod source;
pub mod stmt;
pub mod stmt_syntax;
pub mod stmt_ts;
pub mod summary;
pub mod syntax_lang;
pub mod taint_model;
pub mod taint_syntax;
pub mod taint_ts;
pub mod target;

#[cfg(test)]
mod deps_tests;
#[cfg(test)]
mod flow_tests;
#[cfg(test)]
mod graph_tests;
#[cfg(test)]
mod summary_tests;
#[cfg(test)]
mod tests;
