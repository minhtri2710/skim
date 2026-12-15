//! What navigation packets read: the refreshed index and the workspace (src/nav/context.ts).

use crate::lang::{is_typescript_family, language_of};
use crate::output::packet::EvidenceSource;
use crate::slice::graph::CallGraph;
use crate::store::Store;
use crate::workspace::Workspace;

pub struct NavContext<'a> {
    pub store: &'a Store,
    pub workspace: &'a Workspace,
    pub graph: &'a CallGraph<'a>,
}

pub fn ast() -> EvidenceSource {
    EvidenceSource::new("ast", 1.0)
}

/// Symbols of tree-sitter files: names and ranges are exact, their resolution is not.
pub fn symbol_evidence(file: &str) -> EvidenceSource {
    if is_typescript_family(language_of(file)) {
        ast()
    } else {
        EvidenceSource::new("syntax", 1.0)
    }
}
