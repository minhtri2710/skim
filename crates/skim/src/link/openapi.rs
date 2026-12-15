//! Routes declared by OpenAPI 3 / Swagger 2 documents (src/link/openapi.ts).

use std::sync::LazyLock;

use crate::js::{self, Object, Value};
use crate::jsget::{self, JV};
use crate::jsre::JsRegex;
use crate::model::{Provenance, RouteFact, sha256};
use crate::yaml::{self, Kind};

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
const STACK_OVERFLOW: &str = "Maximum call stack size exceeded.";

pub fn is_api_spec(file: &str) -> bool {
    SPEC_FILE.test(basename(file))
}

fn is_object(v: &JV) -> bool {
    !matches!(
        v,
        JV::V(
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Symbol(_)
        ) | JV::Func
    )
}

fn is_array(v: &JV) -> bool {
    matches!(v, JV::V(Value::Array(_)) | JV::Proto("arrproto"))
}

/// The property names Object.keys gives for an object value.
fn own_keys(v: &JV) -> Vec<String> {
    match v {
        JV::V(Value::Array(a)) => (0..a.len()).map(|i| i.to_string()).collect(),
        other => jsget::keys(other),
    }
}

/// JSON with sorted keys, prose dropped and local $refs inlined (a cycle keeps its $ref). None: a function or symbol.
fn canonical(value: &JV, root: &JV, stack: &mut Vec<String>) -> Result<Option<Value>, String> {
    match value {
        JV::V(Value::Circular) => return Err(STACK_OVERFLOW.into()),
        JV::V(Value::Array(a)) => {
            let mut out = Vec::with_capacity(a.len());
            for x in a {
                out.push(canonical(&JV::V(x.clone()), root, stack)?.unwrap_or(Value::Null));
            }
            return Ok(Some(Value::Array(out)));
        }
        JV::Proto("arrproto") => return Ok(Some(Value::Array(Vec::new()))),
        JV::Func | JV::V(Value::Symbol(_)) => return Ok(None),
        // its enumerable keys include toJSON, so JSON.stringify writes Buffer.prototype.toJSON of the copy
        JV::Proto("bufferproto") => {
            return Ok(Some(
                js::parse_json(r#"{"type":"Buffer","data":[]}"#).unwrap(),
            ));
        }
        v if !is_object(v) => {
            return Ok(Some(match v {
                JV::V(x) => x.clone(),
                _ => unreachable!(),
            }));
        }
        _ => {}
    }
    if let Some(JV::V(Value::String(r))) = jsget::get(value, "$ref")?
        && r.starts_with("#/")
        && !stack.contains(&r)
    {
        let mut at = Some(root.clone());
        for part in r[2..].split('/') {
            let key = part.replace("~1", "/").replace("~0", "~");
            at = match at {
                Some(a) if is_object(&a) && !is_array(&a) => match jsget::get(&a, &key)? {
                    None => Some(JV::V(Value::Null)),
                    Some(JV::V(Value::Circular)) => return Err(STACK_OVERFLOW.into()),
                    x => x,
                },
                _ => Some(JV::V(Value::Null)),
            };
        }
        stack.push(r);
        let out = canonical(&at.unwrap_or(JV::V(Value::Null)), root, stack);
        stack.pop();
        return out;
    }
    let mut keys = own_keys(value);
    js::sort_strings(&mut keys);
    let mut out = Object::new();
    for k in keys {
        if PROSE.contains(&k.as_str()) {
            continue;
        }
        let child = jsget::get(value, &k)?.unwrap_or(JV::V(Value::Null));
        let c = canonical(&child, root, stack)?;
        // out["__proto__"] = x sets the prototype, not a property
        if k == "__proto__" {
            continue;
        }
        if let Some(c) = c {
            out.insert(k, c);
        }
    }
    Ok(Some(Value::Object(out)))
}

/// Path prefix of the API: Swagger 2 basePath, or the path of the first OpenAPI 3 server URL.
fn base_path(doc: &JV) -> Result<String, String> {
    if let Some(JV::V(Value::String(b))) = jsget::get(doc, "basePath")? {
        return Ok(b);
    }
    let servers = jsget::get(doc, "servers")?;
    let url = match &servers {
        Some(s) if is_array(s) => match jsget::get(s, "0")? {
            Some(first) if is_object(&first) && !is_array(&first) => jsget::get(&first, "url")?,
            _ => None,
        },
        _ => None,
    };
    let Some(JV::V(Value::String(url))) = url else {
        return Ok(String::new());
    };
    Ok(match SERVER_ORIGIN.exec(&url) {
        Some(m) => js::slice_utf16(&url, m.end(), usize::MAX),
        None => url,
    })
}

fn type_error(v: Option<&JV>, expr: &str) -> String {
    let what = if matches!(v, Some(JV::V(Value::Null))) {
        "null"
    } else {
        "undefined"
    };
    format!("{what} is not an object (evaluating '{expr}')")
}

fn nullish(v: &Option<JV>) -> bool {
    matches!(v, None | Some(JV::V(Value::Null)))
}

/// (x ?? []) spread into an array.
fn spread_or_empty(v: Option<JV>) -> Result<Vec<JV>, String> {
    match v {
        None | Some(JV::V(Value::Null)) => Ok(Vec::new()),
        Some(x) => jsget::spread(&x),
    }
}

/// canonical() over a contract whose parameters may hold prototype objects or functions.
fn canonical_contract(
    params: Vec<JV>,
    request_body: JV,
    responses: JV,
    root: &JV,
) -> Result<Value, String> {
    let mut stack = Vec::new();
    let mut ps = Vec::with_capacity(params.len());
    for p in &params {
        ps.push(canonical(p, root, &mut stack)?.unwrap_or(Value::Null));
    }
    // keys of the contract object sorted: parameters, requestBody, responses
    let mut out = Object::new();
    out.insert("parameters".into(), Value::Array(ps));
    if let Some(v) = canonical(&request_body, root, &mut stack)? {
        out.insert("requestBody".into(), v);
    }
    if let Some(v) = canonical(&responses, root, &mut stack)? {
        out.insert("responses".into(), v);
    }
    Ok(Value::Object(out))
}

/// Routes an OpenAPI 3 or Swagger 2 document declares, with provenance "declaration". Err carries the message of
/// what the reference threw (a parse failure names the file).
pub fn declared_routes(
    file: &str,
    text: &str,
    service: &str,
    api: &str,
    line_offset: i64,
) -> Result<Vec<RouteFact>, String> {
    let (doc, counter) = yaml::parse_document(text, yaml::Options::default());
    if let Some(e) = doc.errors.first() {
        return Err(format!("cannot parse {file}: {}", e.message));
    }
    let root = JV::V(yaml::to_js(&doc, 100.0)?);
    if !is_object(&root) || is_array(&root) {
        return Ok(Vec::new());
    }
    if !jsget::truthy(jsget::get(&root, "openapi")?.as_ref())
        && !jsget::truthy(jsget::get(&root, "swagger")?.as_ref())
    {
        return Ok(Vec::new());
    }
    let Some(paths) = doc.get("paths").filter(|n| n.is_map()) else {
        return Ok(Vec::new());
    };
    let Kind::Map { items, .. } = &paths.kind else {
        unreachable!()
    };
    let prefix = base_path(&root)?;
    let js_paths = jsget::get(&root, "paths")?.unwrap_or(JV::V(Value::Null));
    let mut out = Vec::new();
    for path_pair in items {
        let (Some(key), Some(value)) = (&path_pair.key, &path_pair.value) else {
            continue;
        };
        let (Some(ks), Kind::Map { items: ops, .. }) = (key.scalar(), &value.kind) else {
            continue;
        };
        let raw = yaml::tojs::sval_to_string(&ks.value);
        let item = get_or_type_error(&js_paths, &raw, "js.paths")?;
        for op_pair in ops {
            let Some(okey) = op_pair.key.as_ref() else {
                continue;
            };
            let Some(os) = okey.scalar() else { continue };
            let method = js::to_lower(&yaml::tojs::sval_to_string(&os.value));
            if !METHODS.contains(&method.as_str()) {
                continue;
            }
            let op = match &item {
                None | Some(JV::V(Value::Null)) => {
                    return Err(type_error(item.as_ref(), "item[method]"));
                }
                Some(i) => jsget::get(i, &method)?,
            };
            let item_ref = item.as_ref().unwrap();
            let mut params = spread_or_empty(jsget::get(item_ref, "parameters")?)?;
            if nullish(&op) {
                return Err(type_error(op.as_ref(), "op.parameters"));
            }
            let op_v = op.unwrap();
            params.extend(spread_or_empty(jsget::get(&op_v, "parameters")?)?);
            let request_body = jsget::get(&op_v, "requestBody")?
                .filter(|v| !matches!(v, JV::V(Value::Null)))
                .unwrap_or(JV::V(Value::Null));
            let responses = jsget::get(&op_v, "responses")?
                .filter(|v| !matches!(v, JV::V(Value::Null)))
                .unwrap_or(JV::V(Value::Null));
            let deprecated = matches!(
                jsget::get(&op_v, "deprecated")?,
                Some(JV::V(Value::Bool(true)))
            );
            let contract = canonical_contract(params, request_body, responses, &root)?;
            let start = line_offset + counter.line_pos(okey.range[0]).line as i64;
            let end_at = match &op_pair.value {
                Some(v) => v.range[1],
                None => okey.range[1],
            };
            let end = line_offset + counter.line_pos(end_at).line as i64;
            let upper = method.to_uppercase();
            out.push(RouteFact {
                service: service.to_string(),
                method: upper.clone(),
                path: normalize_path(&format!("{prefix}{raw}")),
                handler_id: String::new(),
                api: api.to_string(),
                deprecated,
                schema_hash: sha256(&contract.to_json()),
                provenance: Provenance {
                    source: "declaration".into(),
                    file: file.to_string(),
                    start_line: start,
                    end_line: start.max(end),
                    confidence: 1.0,
                    detail: format!("{upper} {prefix}{raw}"),
                },
            });
        }
    }
    Ok(out)
}

fn get_or_type_error(obj: &JV, key: &str, expr: &str) -> Result<Option<JV>, String> {
    if matches!(obj, JV::V(Value::Null)) {
        return Err(format!("null is not an object (evaluating '{expr}[raw]')"));
    }
    jsget::get(obj, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [text, api, lineOffset, expected]: expected is JSON.stringify(declaredRoutes("f.yaml", text, "s", ...)) from the
    /// reference, or "ERR <message>" for what it threw (tests/fixtures/openapi-routes.json).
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
