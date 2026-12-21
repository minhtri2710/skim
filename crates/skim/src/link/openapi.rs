//! Routes declared by OpenAPI 3 / Swagger 2 documents (src/link/openapi.ts).

use std::sync::LazyLock;

use skim_core::js::{self, Object, Value};
use skim_core::jsre::JsRegex;
use skim_core::model::{Provenance, RouteFact, sha256};
use skim_core::yaml::{self, Kind, Node};

use super::catalog::basename;
use super::urls::normalize_path;

static SPEC_FILE: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^(openapi|swagger)[\w.-]*\.(ya?ml|json)$", "i").unwrap());
static SERVER_ORIGIN: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^[a-z][a-z0-9+.-]*:\/\/[^/]*", "i").unwrap());
const METHODS: &[&str] = &[
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];
/// Keys that document an operation without changing its contract.
const PROSE: &[&str] = &[
    "description",
    "summary",
    "example",
    "examples",
    "externalDocs",
];

pub fn is_api_spec(file: &str) -> bool {
    SPEC_FILE.test(basename(file))
}

fn string(node: &Node) -> Option<&str> {
    node.scalar()?.as_str()
}

fn pointer<'a>(root: &'a Node, path: &str) -> Option<&'a Node> {
    path.split('/').try_fold(root, |at, part| {
        match &*at.kind {
            Kind::Seq(items) => {
                if part.starts_with(['+', '0']) && part != "0" {
                    return None;
                }
                items.get(part.parse::<usize>().ok()?)
            }
            Kind::Map(entries) => {
                let key = part.replace("~1", "/").replace("~0", "~");
                entries.iter().find_map(|(k, v)| match k.scalar()? {
                    Value::String(s) if *s == key => Some(v),
                    // Unquoted status codes are YAML numbers.
                    Value::Number(n) if js::number_to_string(*n) == key => Some(v),
                    _ => None,
                })
            }
            Kind::Scalar(_) => None,
        }
    })
}

/// Sort contract fields, omit prose and inline local references. Only the active
/// chain matters: a cycle keeps its reference, siblings expand independently.
fn canonical<'a>(node: &'a Node, root: &'a Node, stack: &mut Vec<&'a str>) -> Value {
    match &*node.kind {
        Kind::Scalar(v) => return v.clone(),
        Kind::Seq(items) => {
            return Value::Array(items.iter().map(|v| canonical(v, root, stack)).collect());
        }
        Kind::Map(_) => {}
    }
    if let Some(path) = node
        .get("$ref")
        .and_then(string)
        .and_then(|r| r.strip_prefix("#/"))
        && !stack.contains(&path)
    {
        let Some(target) = pointer(root, path) else {
            return Value::Null;
        };
        stack.push(path);
        let result = canonical(target, root, stack);
        stack.pop();
        return result;
    }
    let mut fields: Vec<_> = node
        .entries()
        .iter()
        .filter_map(|(k, v)| {
            let key = js::to_display(k.scalar()?);
            (!PROSE.contains(&key.as_str())).then_some((key, v))
        })
        .collect();
    fields.sort_by(|a, b| js::cmp_utf16(&a.0, &b.0));
    Value::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k, canonical(v, root, stack)))
            .collect(),
    )
}

fn base_path(doc: &Node) -> String {
    if let Some(path) = doc.get("basePath").and_then(string) {
        return path.to_owned();
    }
    let Some(Kind::Seq(servers)) = doc.get("servers").map(|s| &*s.kind) else {
        return String::new();
    };
    let Some(url) = servers.first().and_then(|s| s.get("url")).and_then(string) else {
        return String::new();
    };
    match SERVER_ORIGIN.exec(url) {
        Some(m) => js::slice_utf16(url, m.end(), usize::MAX),
        None => url.to_owned(),
    }
}

fn parameters(node: &Node) -> Result<&[Node], usize> {
    let Some(params) = node.get("parameters") else {
        return Ok(&[]);
    };
    match &*params.kind {
        Kind::Seq(items) => Ok(items),
        _ => Err(params.line),
    }
}

fn contract_hash(root: &Node, item: &Node, op: &Node) -> Result<String, usize> {
    let mut stack = Vec::new();
    let params = parameters(item)?
        .iter()
        .chain(parameters(op)?)
        .map(|v| canonical(v, root, &mut stack))
        .collect();
    let mut contract = Object::new();
    contract.insert("parameters".into(), Value::Array(params));
    for key in ["requestBody", "responses"] {
        let value = op
            .get(key)
            .map_or(Value::Null, |v| canonical(v, root, &mut stack));
        contract.insert(key.into(), value);
    }
    Ok(sha256(&Value::Object(contract).to_json()))
}

/// Routes declared by an OpenAPI 3 or Swagger 2 document. Parse errors name the file.
pub fn declared_routes(
    file: &str,
    text: &str,
    service: &str,
    api: &str,
    line_offset: i64,
) -> Result<Vec<RouteFact>, String> {
    let doc = yaml::document(text).map_err(|e| format!("cannot parse {file}: {e}"))?;
    let version = |key| match doc.get(key).and_then(Node::scalar) {
        Some(Value::String(v)) => !v.is_empty(),
        Some(Value::Number(v)) => *v > 0.0,
        _ => false,
    };
    if !version("openapi") && !version("swagger") {
        return Ok(Vec::new());
    }
    let Some(paths) = doc.get("paths") else {
        return Ok(Vec::new());
    };
    let prefix = base_path(&doc);
    let mut out = Vec::new();
    for (key, item) in paths.entries() {
        let Some(ks) = key.scalar() else { continue };
        if matches!(ks, Value::Null) {
            return Err(format!(
                "{file}:{}: OpenAPI path cannot be null",
                line_offset + key.line as i64
            ));
        }
        let raw = js::to_display(ks);
        for (okey, op) in item.entries() {
            let Some(method) = string(okey) else { continue };
            if !METHODS.iter().any(|m| method.eq_ignore_ascii_case(m)) {
                continue;
            }
            let start = line_offset + okey.line as i64;
            let end = line_offset + op.after as i64;
            let upper = method.to_ascii_uppercase();
            let detail = format!("{upper} {prefix}{raw}");
            if !matches!(&*op.kind, Kind::Map(_)) {
                return Err(format!(
                    "{file}:{start}: OpenAPI {detail} operation must be a mapping"
                ));
            }
            let schema_hash = contract_hash(&doc, item, op).map_err(|line| {
                format!(
                    "{file}:{}: OpenAPI {detail} parameters must be an array",
                    line_offset + line as i64
                )
            })?;
            let deprecated = matches!(
                op.get("deprecated").and_then(Node::scalar),
                Some(Value::Bool(true))
            );
            out.push(RouteFact {
                service: service.to_string(),
                method: upper,
                path: normalize_path(&format!("{prefix}{raw}")),
                handler_id: String::new(),
                api: api.to_string(),
                deprecated,
                schema_hash,
                provenance: Provenance {
                    source: "declaration".into(),
                    file: file.to_string(),
                    start_line: start,
                    end_line: start.max(end),
                    confidence: 1.0,
                    detail,
                },
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_only_follow_declared_keys_and_sequence_indices() {
        let doc =
            yaml::document("__proto__: {constructor: [{toString: yes}] }\nx: {__proto__: {k: 1}}")
                .unwrap();
        assert_eq!(
            pointer(&doc, "__proto__/constructor/0/toString").and_then(string),
            Some("yes")
        );
        for missing in [
            "constructor",
            "toString",
            "x/k",
            "x/valueOf",
            "__proto__/constructor/length",
            "__proto__/constructor/00",
        ] {
            assert!(pointer(&doc, missing).is_none(), "{missing}");
        }
        assert_eq!(
            canonical(doc.get("x").unwrap(), &doc, &mut vec![]).to_json(),
            r#"{"__proto__":{"k":1}}"#
        );
    }

    #[test]
    fn status_code_references_follow_the_declared_numeric_key() {
        let doc = yaml::document("responses: {200: success}").unwrap();
        assert_eq!(
            pointer(&doc, "responses/200").and_then(string),
            Some("success")
        );
        assert!(pointer(&doc, "responses/0200").is_none());
    }

    #[test]
    fn embedded_parameter_errors_use_catalog_lines() {
        let err = declared_routes(
            "catalog-info.yaml",
            "swagger: '2.0'\npaths:\n  /items:\n    post:\n      parameters: bad",
            "s",
            "api",
            17,
        )
        .unwrap_err();
        assert_eq!(
            err,
            "catalog-info.yaml:22: OpenAPI POST /items parameters must be an array"
        );
    }

    #[test]
    fn contract_expands_each_branch_and_keeps_only_the_cycle_edge() {
        let doc = yaml::document("a: {next: {$ref: '#/b'}}\nb: {next: {$ref: '#/a'}}\nrefs: [{$ref: '#/a'}, {$ref: '#/a'}]").unwrap();
        let branch = r##"{"next":{"next":{"$ref":"#/a"}}}"##;
        assert_eq!(
            canonical(doc.get("refs").unwrap(), &doc, &mut vec![]).to_json(),
            format!("[{branch},{branch}]")
        );
    }

    #[test]
    fn mixed_case_operations_keep_their_own_typed_parameters_and_metadata() {
        let routes = declared_routes(
            "catalog-info.yaml",
            r#"openapi: 3
paths:
  /pets/{id}:
    parameters: [{name: id, in: path, schema: {type: integer}}]
    GET: {deprecated: true, parameters: [{name: q, in: query}]}
    get: {}
"#,
            "pets",
            "pets-api",
            20,
        )
        .unwrap();
        assert_eq!(routes.len(), 2);
        let first = &routes[0];
        assert_eq!(first.path, "/pets/{}");
        assert!(first.deprecated);
        assert!(!routes[1].deprecated);
        assert_eq!(first.provenance.start_line, 25);
        assert_eq!(first.api, "pets-api");
        assert_eq!(
            first.schema_hash,
            sha256(
                r#"{"parameters":[{"in":"path","name":"id","schema":{"type":"integer"}},{"in":"query","name":"q"}],"requestBody":null,"responses":null}"#
            )
        );
        assert_ne!(first.schema_hash, routes[1].schema_hash);
    }

    /// [text, api, lineOffset, expected routes or exact error including native YAML diagnostics].
    #[test]
    fn routes_match_reference() {
        let cases =
            js::parse_json(include_str!("../../tests/fixtures/openapi-routes.json")).unwrap();
        let mut failures = Vec::new();
        for c in cases.as_array().unwrap() {
            let c = c.as_array().unwrap();
            let (text, api, off, want) = (
                c[0].as_str().unwrap(),
                c[1].as_str().unwrap(),
                c[2].as_f64().unwrap() as i64,
                c[3].as_str().unwrap(),
            );
            let got = match declared_routes("f.yaml", text, "s", api, off) {
                Ok(r) => Value::Array(r.iter().map(RouteFact::to_js).collect()).to_json(),
                Err(m) => format!("ERR {m}"),
            };
            if got != want {
                failures.push(format!("text={text:?}\n want={want}\n  got={got}"));
            }
        }
        assert!(
            failures.is_empty(),
            "{} differ:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}
