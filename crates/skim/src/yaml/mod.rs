//! A port of the `yaml` 2.9.1 package as skim uses it: parse, parseDocument and parseAllDocuments with the
//! core (YAML 1.2) and yaml-1.1 schemas, LineCounter positions, prettified errors and process warnings.

pub mod compose;
pub mod cst;
pub mod errors;
pub mod lexer;
pub mod node;
pub mod scalar;
pub mod stringify;
pub mod tags;
pub mod tojs;

use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

pub use errors::{LineCounter, LinePos, Severity, YamlError};
pub use node::{Document, Item, Kind, MapClass, Node, Pair, SVal, Scalar, ScalarType};

use crate::js::Value;

pub use compose::Options;

fn utf16(src: &str) -> Vec<u16> {
    src.encode_utf16().collect()
}

fn run(
    src: &[u16],
    opts: Options,
    force_doc: bool,
    max_docs: usize,
) -> (Vec<Document>, LineCounter, compose::Errs) {
    let (tokens, line_starts) = cst::Parser::parse(src);
    let mut c = compose::Composer::new(src, opts);
    let docs = c.compose(tokens, force_doc, src.len(), max_docs);
    let errs = std::mem::take(&mut c.errs);
    (docs, LineCounter { line_starts }, errs)
}

/// The yaml documents of a source and the line counter that locates their nodes.
pub struct Parsed {
    pub docs: Vec<Document>,
    pub lines: LineCounter,
}

/// parseAllDocuments(source, { lineCounter }): every document with prettified errors and warnings. An empty
/// stream yields no documents (its stream-level errors go nowhere callers look).
pub fn parse_all_documents(source: &str, opts: Options) -> Parsed {
    let src = utf16(source);
    let (mut docs, lc, _) = run(&src, opts, false, usize::MAX);
    for d in &mut docs {
        for e in d.errors.iter_mut().chain(d.warnings.iter_mut()) {
            errors::prettify(e, &src, &lc);
        }
    }
    Parsed { docs, lines: lc }
}

/// parseDocument(source, { lineCounter }): the first document; a second one is a MULTIPLE_DOCS error.
pub fn parse_document(source: &str, opts: Options) -> (Document, LineCounter) {
    let src = utf16(source);
    let (mut docs, lc, _) = run(&src, opts, true, 2);
    let mut doc = docs.remove(0);
    if let Some(second) = docs.first() {
        doc.errors.push(YamlError {
            severity: Severity::Error,
            code: "MULTIPLE_DOCS",
            message: "Source contains multiple documents; please use YAML.parseAllDocuments()"
                .into(),
            pos: [second.range[0], second.range[1]],
        });
    }
    for e in doc.errors.iter_mut().chain(doc.warnings.iter_mut()) {
        errors::prettify(e, &src, &lc);
    }
    (doc, lc)
}

/// YAML.parse(source): the first document as a JS value. Warnings go to stderr like process.emitWarning;
/// the first error is returned as its message.
pub fn parse(source: &str) -> Result<Value, String> {
    let (doc, _) = parse_document(source, Options::default());
    for w in &doc.warnings {
        emit_warning("YAMLWarning", Some(w.code), &w.message);
    }
    if let Some(e) = doc.errors.first() {
        return Err(e.message.clone());
    }
    to_js(&doc, 100.0)
}

/// Document.toJS({ maxAliasCount }), emitting the warnings toJS raises (collection-valued keys).
pub fn to_js(doc: &Document, max_alias_count: f64) -> Result<Value, String> {
    let (v, warnings) = tojs::document_to_js(doc, max_alias_count).map_err(|t| t.0)?;
    for w in warnings {
        emit_warning("Warning", None, &w);
    }
    Ok(v)
}

static TRACE_HINT_SHOWN: AtomicBool = AtomicBool::new(false);

/// process.emitWarning as the reference runtime printed it: `(node:PID) [CODE] Name: message`, then once per
/// process a hint naming the executable.
pub fn emit_warning(name: &str, code: Option<&str>, message: &str) {
    let pid = std::process::id();
    let code = code.map(|c| format!("[{c}] ")).unwrap_or_default();
    let mut out = format!("(node:{pid}) {code}{name}: {message}\n");
    if !TRACE_HINT_SHOWN.swap(true, Ordering::Relaxed) {
        let exe = std::env::args()
            .next()
            .map(|a| a.rsplit('/').next().unwrap_or("skim").to_string())
            .unwrap_or_else(|| "skim".into());
        out.push_str(&format!(
            "(Use `{exe} --trace-warnings ...` to show where the warning was created)\n"
        ));
    }
    let _ = std::io::stderr().write_all(out.as_bytes());
}

#[cfg(test)]
mod tests;
