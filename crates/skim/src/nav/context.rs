//! What navigation packets read: the refreshed index and the workspace (src/nav/context.ts).

use crate::cite::Sources;
use crate::lang::{is_typescript_family, language_of};
use crate::slice::graph::CallGraph;
use crate::store::Store;
use crate::workspace::Workspace;
use skim_core::output::packet::EvidenceSource;

pub struct NavContext<'a> {
    pub store: &'a Store,
    pub workspace: &'a Workspace,
    pub graph: &'a CallGraph<'a>,
    /// The source text the answers show, verified against store.
    pub sources: Sources<'a>,
}

impl<'a> NavContext<'a> {
    pub fn new(store: &'a Store, workspace: &'a Workspace, graph: &'a CallGraph<'a>) -> Self {
        NavContext {
            store,
            workspace,
            graph,
            sources: Sources::new(workspace, store),
        }
    }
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
