//! Import edges of the indexed modules (src/rules/imports.ts): the importer's file and what the import targets.

use skim_core::model::{EdgeFact, MODULE_NAME};

#[derive(Clone, Debug, PartialEq)]
pub struct ImportEdge {
    pub from: String,
    /// Project file, when the import targets one.
    pub to_file: Option<String>,
    /// External package, when the import targets one.
    pub to_package: Option<String>,
    /// The specifier of an import that resolves to neither.
    pub to_unresolved: Option<String>,
    pub edge: EdgeFact,
}

const UNRESOLVED: &str = "unresolved:";

fn file_of(module_id: &str) -> Option<String> {
    let suffix = format!("#{MODULE_NAME}");
    let file = module_id.strip_suffix(suffix.as_str())?;
    (!module_id.starts_with("ext:") && !module_id.starts_with(UNRESOLVED)).then(|| file.to_string())
}

/// Import edges whose importer is a project module, toward a project file, an external package or an unresolved
/// specifier; other edge kinds are skipped.
pub fn import_edges(edges: &[EdgeFact]) -> Vec<ImportEdge> {
    edges
        .iter()
        .filter(|e| e.kind == "imports")
        .filter_map(|edge| {
            let from = file_of(&edge.from_id)?;
            let mut out = ImportEdge {
                from,
                to_file: None,
                to_package: None,
                to_unresolved: None,
                edge: edge.clone(),
            };
            if let Some(spec) = edge.to_id.strip_prefix(UNRESOLVED) {
                out.to_unresolved = Some(spec.to_string());
            } else if let Some(f) = file_of(&edge.to_id) {
                out.to_file = Some(f);
            } else {
                let pkg = edge
                    .to_id
                    .strip_prefix("ext:")
                    .and_then(|r| r.strip_suffix(suffix_module()))?;
                // /^ext:(.+)#<module>$/ needs a non-empty package name
                if pkg.is_empty() {
                    return None;
                }
                out.to_package = Some(pkg.to_string());
            }
            Some(out)
        })
        .collect()
}

fn suffix_module() -> &'static str {
    "#<module>"
}

impl ImportEdge {
    /// What an import targets, for messages: the file, the package or the unresolved specifier.
    pub fn target(&self) -> &str {
        self.to_file
            .as_deref()
            .or(self.to_package.as_deref())
            .or(self.to_unresolved.as_deref())
            .unwrap_or("")
    }

    pub fn dependency_types(&self) -> &[String] {
        self.edge.dependency_types.as_deref().unwrap_or(&[])
    }

    pub fn location(&self) -> skim_core::model::Location {
        skim_core::model::Location {
            file: self.from.clone(),
            start_line: self.edge.provenance.start_line,
            end_line: self.edge.provenance.end_line,
        }
    }
}
