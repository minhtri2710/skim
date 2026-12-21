//! Backstage catalog-info.yaml entities (src/link/catalog.ts).

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::workspace::Workspace;
use crate::{fsx, npath};
use skim_core::js::{self, Value};
use skim_core::jsre::JsRegex;
use skim_core::model::{ComponentFact, Provenance};
use skim_core::yaml::{self, Kind, Node};

static CATALOG_FILE: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^catalog-info\.ya?ml$", "").unwrap());
static SCHEME: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^[a-z][a-z0-9+.-]*:", "i").unwrap());
static KIND_PREFIX: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^[A-Za-z]+:", "").unwrap());
/// Backstage placeholders that read a file next to the catalog file.
const FILE_SUBSTITUTIONS: &[&str] = &["$text", "$yaml", "$json"];

pub fn basename(file: &str) -> &str {
    file.rsplit('/').next().unwrap_or(file)
}

fn is_catalog_file(file: &str) -> bool {
    CATALOG_FILE.test(basename(file))
}

/// A Component entity and the logical directory of its catalog file ("" or "<dir>/").
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogComponent {
    pub name: String,
    pub dir: String,
    pub component: ComponentFact,
}

/// An OpenAPI document: its logical file, its text and the file line before the text's first line.
#[derive(Clone, Debug, PartialEq)]
pub struct ApiDefinition {
    pub file: String,
    pub text: String,
    pub line_offset: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CatalogApi {
    pub name: String,
    pub owner: String,
    pub ty: String,
    pub definition: Option<ApiDefinition>,
    pub provenance: Provenance,
}

#[derive(Debug, Default)]
pub struct Catalog {
    pub components: Vec<CatalogComponent>,
    pub apis: IndexMap<String, CatalogApi>,
    pub warnings: Vec<String>,
}

fn field<'a>(node: Option<&'a Node>, key: &str) -> &'a str {
    node.and_then(|n| n.get(key))
        .and_then(Node::scalar)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// "api:default/payments" and "payments" name the same entity: the kind and the default namespace are dropped.
fn entity_name(r: &str) -> &str {
    let no_kind = match KIND_PREFIX.exec(r) {
        Some(m) => &r[m.end()..], // The matched prefix is ASCII.
        None => r,
    };
    no_kind.strip_prefix("default/").unwrap_or(no_kind)
}

fn names(node: Option<&Node>) -> Vec<String> {
    let Some(Kind::Seq(items)) = node.map(|n| &*n.kind) else {
        return Vec::new();
    };
    let mut out: Vec<_> = items
        .iter()
        .filter_map(Node::scalar)
        .filter_map(Value::as_str)
        .map(entity_name)
        .collect();
    out.sort_unstable_by(|a, b| js::cmp_utf16(a, b));
    out.dedup();
    out.into_iter().map(str::to_owned).collect()
}

fn definition_of(
    node: Option<&Node>,
    file: &str,
    present: &HashSet<&str>,
    ws: &Workspace,
    warn: &mut Vec<String>,
    name: &str,
) -> Result<Option<ApiDefinition>, String> {
    let Some(node) = node else { return Ok(None) };
    if let Some(Value::String(text)) = node.scalar() {
        let at = node.line as i64;
        return Ok(Some(ApiDefinition {
            file: file.to_string(),
            text: text.clone(),
            line_offset: if node.block_scalar { at } else { at - 1 },
        }));
    }
    for key in FILE_SUBSTITUTIONS {
        let Some(Value::String(r)) = node.get(key).and_then(Node::scalar) else {
            continue;
        };
        if SCHEME.test(r) {
            warn.push(format!("catalog: {file}: API {name} definition {key} {r} is not a local file; skim does not fetch it"));
            return Ok(None);
        }
        let target = npath::normalize(&npath::join(&[&npath::dirname(file), r]));
        if !present.contains(target.as_str()) {
            warn.push(format!(
                "catalog: {file}: API {name} definition {key} {r} names no indexed file ({target})"
            ));
            return Ok(None);
        }
        let text = fsx::read_utf8(Path::new(&ws.abs_path(&target)?))?;
        return Ok(Some(ApiDefinition {
            file: target,
            text,
            line_offset: 0,
        }));
    }
    warn.push(format!("catalog: {file}: API {name} definition is neither text nor a $text/$yaml/$json file reference"));
    Ok(None)
}

/// Component and API entities of every YAML document of the workspace's catalog-info.yaml files. A file that
/// does not parse, or an entity without metadata.name, is a caveat; a document whose aliases fail is an error.
pub fn read_catalog(ws: &Workspace, files: &[String]) -> Result<Catalog, String> {
    let present: HashSet<&str> = files.iter().map(String::as_str).collect();
    let mut out = Catalog::default();
    for file in files.iter().filter(|f| is_catalog_file(f)) {
        let text = fsx::read_utf8(Path::new(&ws.abs_path(file)?))?;
        let docs = match yaml::documents(&text) {
            Ok(docs) => docs,
            Err(yaml::Error::Alias(e)) => return Err(format!("cannot parse {file}: {e}")),
            Err(yaml::Error::Invalid(e)) => {
                out.warnings
                    .push(format!("catalog: cannot parse {file}: {e}"));
                continue;
            }
        };
        for doc in &docs {
            let kind = field(Some(doc), "kind");
            if kind != "Component" && kind != "API" {
                continue;
            }
            let start_line = doc.line as i64;
            let end_line = doc.end_line as i64;
            let metadata = doc.get("metadata");
            let spec = doc.get("spec");
            let raw_name = field(metadata, "name");
            if raw_name.is_empty() {
                out.warnings.push(format!(
                    "catalog: {file}:{start_line}: {kind} entity without metadata.name skipped"
                ));
                continue;
            }
            let ns = field(metadata, "namespace");
            let name = if ns.is_empty() || ns == "default" {
                raw_name.to_owned()
            } else {
                format!("{ns}/{raw_name}")
            };
            let provenance = Provenance {
                source: "declaration".into(),
                file: file.clone(),
                start_line,
                end_line,
                confidence: 1.0,
                detail: format!("{kind} {name}"),
            };
            if kind == "Component" {
                let dir = match file.rfind('/') {
                    Some(i) => file[..=i].to_string(),
                    None => String::new(),
                };
                out.components.push(CatalogComponent {
                    name,
                    dir,
                    component: ComponentFact {
                        owner: field(spec, "owner").to_owned(),
                        system: field(spec, "system").to_owned(),
                        lifecycle: field(spec, "lifecycle").to_owned(),
                        provides_apis: names(spec.and_then(|s| s.get("providesApis"))),
                        consumes_apis: names(spec.and_then(|s| s.get("consumesApis"))),
                        provenance,
                    },
                });
            } else if let Some(first) = out.apis.get(&name) {
                let msg = format!(
                    "catalog: {file}:{start_line}: API {name} is declared again (first at {}:{}); skipped",
                    first.provenance.file, first.provenance.start_line
                );
                out.warnings.push(msg);
            } else {
                let owner = field(spec, "owner").to_owned();
                let ty = field(spec, "type").to_owned();
                let definition = definition_of(
                    spec.and_then(|s| s.get("definition")),
                    file,
                    &present,
                    ws,
                    &mut out.warnings,
                    &name,
                )?;
                out.apis.insert(
                    name.clone(),
                    CatalogApi {
                        name,
                        owner,
                        ty,
                        definition,
                        provenance,
                    },
                );
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_names_and_metadata_are_explicit() {
        let dir = crate::tmpdir::TmpDir::new("catalog-fields");
        let file = "catalog-info.yaml";
        std::fs::write(dir.join(file), "kind: Component\nmetadata: {name: __proto__, namespace: team}\nspec: {owner: constructor, providesApis: [toString, api:default/toString, __proto__]}\n---\nkind: API\nmetadata: {__proto__: {name: hidden}}\n").unwrap();
        let ws = crate::workspace::load_workspace(dir.str()).unwrap();
        let catalog = read_catalog(&ws, &[file.into()]).unwrap();
        assert_eq!(catalog.components[0].name, "team/__proto__");
        let component = &catalog.components[0].component;
        assert_eq!(component.owner, "constructor");
        assert_eq!(component.provides_apis, ["__proto__", "toString"]);
        assert!(catalog.apis.is_empty());
        assert_eq!(catalog.warnings.len(), 1);
    }

    #[test]
    fn catalog_rejects_cyclic_definitions() {
        let dir = crate::tmpdir::TmpDir::new("catalog-cycle");
        let file = "catalog-info.yaml";
        std::fs::write(dir.join(file), "kind: API\nspec: &spec {definition: *spec}").unwrap();
        let ws = crate::workspace::load_workspace(dir.str()).unwrap();
        assert!(read_catalog(&ws, &[file.into()]).is_err());
    }

    #[test]
    fn embedded_api_lines_refer_to_the_catalog_file() {
        let dir = crate::tmpdir::TmpDir::new("catalog-block");
        let file = "catalog-info.yaml";
        std::fs::write(dir.join(file),"---\nkind: API\nmetadata: {name: pets}\nspec:\n  type: openapi\n  definition: |-\n    openapi: 3.0.0\n    paths:\n      /pets:\n        get: {}\n---\nkind: Component\nmetadata: {name: svc}\n").unwrap();
        let ws = crate::workspace::load_workspace(dir.str()).unwrap();
        let catalog = read_catalog(&ws, &[file.into()]).unwrap();
        let api = &catalog.apis["pets"];
        assert_eq!(
            (api.provenance.start_line, api.provenance.end_line),
            (1, 10)
        );
        let def = api.definition.as_ref().unwrap();
        let routes =
            crate::link::openapi::declared_routes(file, &def.text, "svc", "pets", def.line_offset)
                .unwrap();
        assert_eq!(routes[0].provenance.start_line, 10);
    }
}
