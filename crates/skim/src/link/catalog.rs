//! Backstage catalog-info.yaml entities (src/link/catalog.ts).

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::js::{self, Value};
use crate::jsget::{self, JV};
use crate::jsre::JsRegex;
use crate::model::{ComponentFact, Provenance};
use crate::workspace::Workspace;
use crate::yaml::{self, Document, LineCounter, ScalarType};
use crate::{fsx, npath};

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

fn str_of(v: Option<&JV>) -> String {
    match v {
        Some(JV::V(Value::String(s))) => s.clone(),
        _ => String::new(),
    }
}

/// obj(v): v when it is a non-array object, else {}.
fn obj_of(v: Option<JV>) -> JV {
    match v {
        Some(x) if jsget::is_plain_object_like(&x) => x,
        _ => JV::V(Value::Object(js::Object::new())),
    }
}

fn prop(v: &JV, key: &str) -> Result<Option<JV>, String> {
    jsget::get(v, key)
}

/// "api:default/payments" and "payments" name the same entity: the kind and the default namespace are dropped.
fn entity_name(r: &str) -> String {
    let no_kind = match KIND_PREFIX.exec(r) {
        Some(m) => js::slice_utf16(r, m.end(), usize::MAX),
        None => r.to_string(),
    };
    no_kind
        .strip_prefix("default/")
        .map(str::to_string)
        .unwrap_or(no_kind)
}

fn names(v: Option<&JV>) -> Vec<String> {
    let Some(JV::V(Value::Array(a))) = v else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for x in a {
        if let Value::String(s) = x {
            let n = entity_name(s);
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    js::sort_strings(&mut out);
    out
}

#[allow(clippy::too_many_arguments)]
fn definition_of(
    doc: &Document,
    file: &str,
    counter: &LineCounter,
    present: &HashSet<&str>,
    ws: &Workspace,
    warn: &mut Vec<String>,
    name: &str,
) -> Result<Option<ApiDefinition>, String> {
    let node = doc
        .get("spec")
        .filter(|n| n.is_collection())
        .and_then(|spec| spec.get("definition"));
    let Some(node) = node else { return Ok(None) };
    if let Some(sc) = node.scalar()
        && let yaml::SVal::Str(text) = &sc.value
    {
        let at = counter.line_pos(node.range[0]).line as i64;
        let block = matches!(
            sc.ty,
            Some(ScalarType::BlockLiteral | ScalarType::BlockFolded)
        );
        return Ok(Some(ApiDefinition {
            file: file.to_string(),
            text: text.clone(),
            line_offset: if block { at } else { at - 1 },
        }));
    }
    if node.is_map() {
        let def = obj_of(Some(JV::V(yaml::tojs::to_json_no_ctx(node))));
        for key in FILE_SUBSTITUTIONS {
            let Some(JV::V(Value::String(r))) = prop(&def, key)? else {
                continue;
            };
            if SCHEME.test(&r) {
                warn.push(format!("catalog: {file}: API {name} definition {key} {r} is not a local file; skim does not fetch it"));
                return Ok(None);
            }
            let target = npath::normalize(&npath::join(&[&npath::dirname(file), &r]));
            if !present.contains(target.as_str()) {
                warn.push(format!("catalog: {file}: API {name} definition {key} {r} names no indexed file ({target})"));
                return Ok(None);
            }
            let text = fsx::read_utf8(Path::new(&ws.abs_path(&target)?))?;
            return Ok(Some(ApiDefinition {
                file: target,
                text,
                line_offset: 0,
            }));
        }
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
        let parsed = yaml::parse_all_documents(&text, yaml::Options::default());
        let counter = &parsed.lines;
        if let Some(broken) = parsed.docs.iter().find(|d| !d.errors.is_empty()) {
            let first = broken.errors[0]
                .message
                .split('\n')
                .next()
                .unwrap_or_default()
                .to_string();
            out.warnings
                .push(format!("catalog: cannot parse {file}: {first}"));
            continue;
        }
        for doc in &parsed.docs {
            let entity = obj_of(Some(JV::V(yaml::to_js(doc, 100.0)?)));
            let kind = str_of(prop(&entity, "kind")?.as_ref());
            if kind != "Component" && kind != "API" {
                continue;
            }
            let start_line = counter.line_pos(doc.range[0]).line as i64;
            let end_line = start_line.max(
                counter
                    .line_pos(doc.range[0].max(doc.range[1].saturating_sub(1)))
                    .line as i64,
            );
            let metadata = obj_of(prop(&entity, "metadata")?);
            let spec = obj_of(prop(&entity, "spec")?);
            let raw_name = str_of(prop(&metadata, "name")?.as_ref());
            if raw_name.is_empty() {
                out.warnings.push(format!(
                    "catalog: {file}:{start_line}: {kind} entity without metadata.name skipped"
                ));
                continue;
            }
            let ns = str_of(prop(&metadata, "namespace")?.as_ref());
            let name = if ns.is_empty() || ns == "default" {
                raw_name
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
                        owner: str_of(prop(&spec, "owner")?.as_ref()),
                        system: str_of(prop(&spec, "system")?.as_ref()),
                        lifecycle: str_of(prop(&spec, "lifecycle")?.as_ref()),
                        provides_apis: names(prop(&spec, "providesApis")?.as_ref()),
                        consumes_apis: names(prop(&spec, "consumesApis")?.as_ref()),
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
                let owner = str_of(prop(&spec, "owner")?.as_ref());
                let ty = str_of(prop(&spec, "type")?.as_ref());
                let definition =
                    definition_of(doc, file, counter, &present, ws, &mut out.warnings, &name)?;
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
