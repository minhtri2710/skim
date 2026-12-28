//! SCIP export: the indexed facts as a scip.Index (https://github.com/sourcegraph/scip), written from the store with the
//! hand-encoded wire format of scip.rs.
//!
//! Symbols are global: `skim . <project> . <file path as namespaces>/<enclosing types>#<name><suffix>`, the
//! project "." when it has no name. A definition occurrence spans the declaration (skim stores the range of the whole
//! declaration, not of its name), and a reference occurrence the use. Roles: definition, import for import references,
//! write for writes, read for the rest.

pub mod scip;

use std::collections::{BTreeMap, HashMap};

use crate::error::Result;
use crate::ops::Session;
use crate::scan::conceal::Concealer;
use scip::{
    Document, Index, Occurrence, ROLE_DEFINITION, ROLE_IMPORT, ROLE_READ, ROLE_WRITE, Relationship,
    SymbolInformation,
};
use skim_core::model::{MODULE_NAME, SymbolFact};

/// scip.SymbolInformation.Kind values of skim's symbol kinds.
fn information_kind(kind: &str) -> i32 {
    match kind {
        "class" => 7,
        "enum" => 11,
        "field" => 15,
        "function" | "arrow" | "route-handler" => 17,
        "interface" => 21,
        "method" => 26,
        "module" => 29,
        "table" => 49,
        "type" => 55,
        "variable" => 61,
        _ => 0,
    }
}

/// scip.Language names of the languages skim indexes; others keep their name.
fn language_name(language: &str) -> String {
    match language {
        "typescript" => "TypeScript",
        "javascript" => "JavaScript",
        "python" => "Python",
        "go" => "Go",
        "java" => "Java",
        "kotlin" => "Kotlin",
        "csharp" => "CSharp",
        "rust" => "Rust",
        "sql" => "SQL",
        "bash" => "Shell",
        "css" => "CSS",
        other => other,
    }
    .to_string()
}

fn is_simple(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-' | b'$'))
}

/// A descriptor name, backtick-escaped when it is not a simple identifier.
fn escaped(name: &str) -> String {
    if is_simple(name) {
        name.to_string()
    } else {
        format!("`{}`", name.replace('`', "``"))
    }
}

/// The symbol string of a fact id ("dir/file.ts#Outer.inner") of a project's file.
fn symbol_string(project: &str, s: &SymbolFact) -> String {
    // "." stands for an empty name: two spaces in a row would be an escaped space of one name
    let package = if project.is_empty() {
        ".".to_string()
    } else {
        project.replace(' ', "  ")
    };
    let mut out = format!("skim . {package} . ");
    for segment in s.file.split('/') {
        out.push_str(&escaped(segment));
        out.push('/');
    }
    let qualified = &s.id[s.file.len() + 1..];
    if qualified == MODULE_NAME {
        return out;
    }
    let parts: Vec<&str> = if qualified.split('.').all(is_simple) {
        qualified.split('.').collect()
    } else {
        vec![qualified]
    };
    for (i, part) in parts.iter().enumerate() {
        out.push_str(&escaped(part));
        out.push_str(if i + 1 < parts.len() {
            "#"
        } else {
            match s.kind.as_str() {
                "class" | "interface" | "type" | "enum" | "table" => "#",
                "function" | "arrow" | "method" | "route-handler" => "().",
                _ => ".",
            }
        });
    }
    out
}

/// 0-based SCIP range of a 1-based range.
fn scip_range(r: &skim_core::model::Range) -> Vec<i32> {
    let (l, c) = (
        r.start_line.max(1) as i32 - 1,
        r.start_col.max(1) as i32 - 1,
    );
    let (el, ec) = (r.end_line.max(1) as i32 - 1, r.end_col.max(1) as i32 - 1);
    if l == el {
        vec![l, c, ec.max(c)]
    } else {
        vec![l, c, el, ec]
    }
}

/// The index as scip.Index bytes; the same facts give the same bytes.
pub fn scip_index(session: &Session) -> Result<Vec<u8>> {
    let store = &session.store;
    let ws = &session.workspace;
    let files = store.list_files()?;
    let symbols = store.list_symbols(None)?;
    let project_of = |file: &str| ws.project_of(file).map_or("", |p| p.name.as_str());
    let named: HashMap<&str, String> = symbols
        .iter()
        .map(|s| (s.id.as_str(), symbol_string(project_of(&s.file), s)))
        .collect();

    let mut documents: BTreeMap<&str, Document> = files
        .iter()
        .map(|f| {
            (
                f.path.as_str(),
                Document {
                    language: language_name(&f.language),
                    relative_path: f.path.clone(),
                    occurrences: Vec::new(),
                    symbols: Vec::new(),
                },
            )
        })
        .collect();

    let concealer = Concealer::new(session)?;
    let mut relationships: HashMap<&str, Vec<Relationship>> = HashMap::new();
    let overrides = store.list_edges(Some("overrides"))?;
    for e in &overrides {
        if let Some(to) = named.get(e.to_id.as_str()) {
            relationships
                .entry(e.from_id.as_str())
                .or_default()
                .push(Relationship {
                    symbol: to.clone(),
                    is_implementation: true,
                });
        }
    }

    for s in &symbols {
        let Some(doc) = documents.get_mut(s.file.as_str()) else {
            continue;
        };
        let symbol = named[s.id.as_str()].clone();
        let mut documentation = vec![s.kind.clone()];
        let file = [s.file.clone()].into();
        for d in &s.decorators {
            documentation.push(concealer.text(d, &file)?);
        }
        let mut rels = relationships.remove(s.id.as_str()).unwrap_or_default();
        rels.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        let enclosing_symbol = match s.id[s.file.len() + 1..].rfind('.') {
            Some(dot) if s.kind != "module" => {
                let parent = format!("{}#{}", s.file, &s.id[s.file.len() + 1..][..dot]);
                named.get(parent.as_str()).cloned().unwrap_or_default()
            }
            _ => String::new(),
        };
        doc.symbols.push(SymbolInformation {
            symbol: symbol.clone(),
            documentation,
            relationships: rels,
            kind: information_kind(&s.kind),
            display_name: s.name.clone(),
            signature: concealer.text(&s.signature, &file)?,
            language: doc.language.clone(),
            enclosing_symbol,
        });
        if s.kind != "module" {
            let range = scip_range(&s.range);
            doc.occurrences.push(Occurrence {
                range: range.clone(),
                symbol,
                roles: ROLE_DEFINITION,
                enclosing_range: range,
            });
        }
    }

    for r in store.list_refs()? {
        let (Some(symbol), Some(doc)) = (
            named.get(r.to_id.as_str()),
            documents.get_mut(r.provenance.file.as_str()),
        ) else {
            continue;
        };
        let roles = match r.kind.as_str() {
            "import" => ROLE_IMPORT,
            "write" => ROLE_WRITE,
            _ => ROLE_READ,
        };
        doc.occurrences.push(Occurrence {
            range: scip_range(&r.range),
            symbol: symbol.clone(),
            roles,
            enclosing_range: Vec::new(),
        });
    }

    let mut documents: Vec<Document> = documents.into_values().collect();
    for d in &mut documents {
        d.symbols.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        d.occurrences
            .sort_by(|a, b| (&a.range, &a.symbol, a.roles).cmp(&(&b.range, &b.symbol, b.roles)));
    }
    Ok(Index {
        tool_name: "skim".into(),
        tool_version: env!("CARGO_PKG_VERSION").into(),
        project_root: format!("file://{}", session.root),
        documents,
    }
    .encode())
}

#[cfg(test)]
mod tests;
