//! The facts skim records (src/model.ts): plain data with the reference's field names in snake case.

use sha2::{Digest, Sha256};

use crate::js;

#[derive(Clone, Debug, PartialEq)]
pub struct Provenance {
    /// ast, type, syntax, scope, lsp, declaration, scan, rule, decision, git
    pub source: String,
    pub file: String,
    pub start_line: i64,
    pub end_line: i64,
    /// 0..1
    pub confidence: f64,
    pub detail: String,
}

/// 1-based lines and columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Range {
    pub start_line: i64,
    pub start_col: i64,
    pub end_line: i64,
    pub end_col: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectFact {
    pub name: String,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFact {
    pub path: String,
    pub project: String,
    pub language: String,
    pub content_hash: String,
    pub merkle_hash: String,
    /// Whether its text holds a value that answers conceal; never which.
    pub secrets: bool,
    /// Whether a value was concealed in what the index stores of it, its own or that of another file.
    pub concealed: bool,
}

pub const MODULE_NAME: &str = "<module>";

#[derive(Clone, Debug, PartialEq)]
pub struct SymbolFact {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub file: String,
    pub range: Range,
    pub exported: bool,
    pub signature: String,
    pub body_hash: String,
    pub decorators: Vec<String>,
    /// Set by the index where a secret was concealed in the signature: a hash of the signature before that and its
    /// length ("<12 hex digits>:<UTF-16 units>"), so that another secret is another signature. Only compared, never
    /// shown. A weak secret can be guessed from it, as from the hashes of its file.
    pub concealed: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EdgeFact {
    pub from_id: String,
    pub to_id: String,
    pub kind: String,
    /// Imports edges only (Some, possibly empty); None for other kinds.
    pub dependency_types: Option<Vec<String>>,
    pub provenance: Provenance,
}

pub const REF_KINDS: &[&str] = &["call", "read", "write", "type", "import"];
pub const DYNAMIC_MEMBER_ACCESS: &str = "dynamic member access";

#[derive(Clone, Debug, PartialEq)]
pub struct RefFact {
    pub from_id: String,
    pub to_id: String,
    pub kind: String,
    pub range: Range,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EffectFact {
    pub symbol_id: String,
    pub kind: String,
    pub target: String,
    pub operation: String,
    pub idempotent: bool,
    pub columns: Vec<String>,
    pub call_site: Range,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EntryPointFact {
    pub symbol_id: String,
    pub kind: String,
    pub retryable: bool,
    pub detail: String,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ComponentFact {
    pub owner: String,
    pub system: String,
    pub lifecycle: String,
    pub provides_apis: Vec<String>,
    pub consumes_apis: Vec<String>,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServiceFact {
    pub name: String,
    pub dir: String,
    pub manifest: String,
    pub component: Option<ComponentFact>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RouteFact {
    pub service: String,
    pub method: String,
    pub path: String,
    pub handler_id: String,
    pub api: String,
    pub deprecated: bool,
    pub schema_hash: String,
    pub provenance: Provenance,
}

pub fn route_key(service: &str, method: &str, path: &str) -> String {
    format!("route:{service} {method} {path}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub file: String,
    pub start_line: i64,
    pub end_line: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FindingFact {
    pub id: String,
    pub rule_id: String,
    pub severity: String,
    pub message: String,
    pub location: Location,
    /// JSON-serializable evidence slice.
    pub evidence: js::Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VerdictFact {
    pub finding_id: String,
    pub input_hash: String,
    pub model: String,
    pub verdict: String,
    pub probability: f64,
}

pub fn symbol_id(file: &str, qualified_name: &str) -> String {
    format!("{file}#{qualified_name}")
}

pub fn module_id(file: &str) -> String {
    symbol_id(file, MODULE_NAME)
}

/// Hex sha256 of the text's UTF-8 bytes.
pub fn sha256(text: &str) -> String {
    sha256_bytes(text.as_bytes())
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn finding_id(rule_id: &str, location: &Location, evidence_symbol_ids: &[String]) -> String {
    let mut ids: Vec<String> = evidence_symbol_ids.to_vec();
    js::sort_strings(&mut ids);
    ids.dedup();
    let ids_json = ids
        .iter()
        .map(|s| js::quote(s))
        .collect::<Vec<_>>()
        .join(",");
    sha256(&format!(
        "[{},{},{},{},[{ids_json}]]",
        js::quote(rule_id),
        js::quote(&location.file),
        js::number_to_string(location.start_line as f64),
        js::number_to_string(location.end_line as f64)
    ))
}

fn obj(fields: Vec<(&str, js::Value)>) -> js::Value {
    js::Value::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}
fn s(v: &str) -> js::Value {
    js::Value::str(v)
}
fn n(v: i64) -> js::Value {
    js::Value::Number(v as f64)
}
fn strs(v: &[String]) -> js::Value {
    js::Value::Array(v.iter().map(|x| s(x)).collect())
}

/// The facts as the JS objects the reference handed to output and JSON.stringify.
impl Provenance {
    pub fn to_js(&self) -> js::Value {
        obj(vec![
            ("source", s(&self.source)),
            ("file", s(&self.file)),
            ("startLine", n(self.start_line)),
            ("endLine", n(self.end_line)),
            ("confidence", js::Value::Number(self.confidence)),
            ("detail", s(&self.detail)),
        ])
    }
}

impl Range {
    pub fn to_js(&self) -> js::Value {
        obj(vec![
            ("startLine", n(self.start_line)),
            ("startCol", n(self.start_col)),
            ("endLine", n(self.end_line)),
            ("endCol", n(self.end_col)),
        ])
    }
}

impl SymbolFact {
    /// What tells a signature from others, before a secret was concealed in it.
    pub fn signature_mark(signature: &str) -> String {
        let hash = sha256(&format!("skim signature\0{signature}"));
        format!("{}:{}", &hash[..12], js::utf16_len(signature))
    }

    /// The mark of this symbol's signature as its source has it.
    pub fn mark(&self) -> String {
        if self.concealed.is_empty() {
            Self::signature_mark(&self.signature)
        } else {
            self.concealed.clone()
        }
    }

    /// The length of the signature as its source has it, in UTF-16 units.
    pub fn signature_len(&self) -> usize {
        self.concealed
            .split_once(':')
            .and_then(|(_, n)| n.parse().ok())
            .unwrap_or_else(|| js::utf16_len(&self.signature))
    }

    /// Whether a text of the source is this symbol's signature.
    pub fn signed(&self, text: &str) -> bool {
        if self.concealed.is_empty() {
            self.signature == text
        } else {
            self.concealed == Self::signature_mark(text)
        }
    }

    /// Whether two symbols have one signature in their sources.
    pub fn same_signature(&self, other: &SymbolFact) -> bool {
        if self.concealed.is_empty() && other.concealed.is_empty() {
            self.signature == other.signature
        } else {
            self.mark() == other.mark()
        }
    }

    pub fn to_js(&self) -> js::Value {
        obj(vec![
            ("id", s(&self.id)),
            ("kind", s(&self.kind)),
            ("name", s(&self.name)),
            ("file", s(&self.file)),
            ("range", self.range.to_js()),
            ("exported", js::Value::Bool(self.exported)),
            ("signature", s(&self.signature)),
            ("bodyHash", s(&self.body_hash)),
            ("decorators", strs(&self.decorators)),
        ])
    }
}

impl EdgeFact {
    pub fn to_js(&self) -> js::Value {
        let mut f = vec![
            ("fromId", s(&self.from_id)),
            ("toId", s(&self.to_id)),
            ("kind", s(&self.kind)),
        ];
        if let Some(d) = &self.dependency_types {
            f.push(("dependencyTypes", strs(d)));
        }
        f.push(("provenance", self.provenance.to_js()));
        obj(f)
    }
}

impl RefFact {
    pub fn to_js(&self) -> js::Value {
        obj(vec![
            ("fromId", s(&self.from_id)),
            ("toId", s(&self.to_id)),
            ("kind", s(&self.kind)),
            ("range", self.range.to_js()),
            ("provenance", self.provenance.to_js()),
        ])
    }
}

impl ComponentFact {
    pub fn to_js(&self) -> js::Value {
        obj(vec![
            ("owner", s(&self.owner)),
            ("system", s(&self.system)),
            ("lifecycle", s(&self.lifecycle)),
            ("providesApis", strs(&self.provides_apis)),
            ("consumesApis", strs(&self.consumes_apis)),
            ("provenance", self.provenance.to_js()),
        ])
    }
}

impl ServiceFact {
    pub fn to_js(&self) -> js::Value {
        obj(vec![
            ("name", s(&self.name)),
            ("dir", s(&self.dir)),
            ("manifest", s(&self.manifest)),
            (
                "component",
                self.component
                    .as_ref()
                    .map_or(js::Value::Null, ComponentFact::to_js),
            ),
        ])
    }
}

impl RouteFact {
    pub fn to_js(&self) -> js::Value {
        obj(vec![
            ("service", s(&self.service)),
            ("method", s(&self.method)),
            ("path", s(&self.path)),
            ("handlerId", s(&self.handler_id)),
            ("api", s(&self.api)),
            ("deprecated", js::Value::Bool(self.deprecated)),
            ("schemaHash", s(&self.schema_hash)),
            ("provenance", self.provenance.to_js()),
        ])
    }
}

impl EffectFact {
    pub fn to_js(&self) -> js::Value {
        obj(vec![
            ("symbolId", s(&self.symbol_id)),
            ("kind", s(&self.kind)),
            ("target", s(&self.target)),
            ("operation", s(&self.operation)),
            ("idempotent", js::Value::Bool(self.idempotent)),
            ("columns", strs(&self.columns)),
            ("callSite", self.call_site.to_js()),
            ("provenance", self.provenance.to_js()),
        ])
    }
}

impl EntryPointFact {
    pub fn to_js(&self) -> js::Value {
        obj(vec![
            ("symbolId", s(&self.symbol_id)),
            ("kind", s(&self.kind)),
            ("retryable", js::Value::Bool(self.retryable)),
            ("detail", s(&self.detail)),
            ("provenance", self.provenance.to_js()),
        ])
    }
}

impl FindingFact {
    pub fn to_js(&self) -> js::Value {
        obj(vec![
            ("id", s(&self.id)),
            ("ruleId", s(&self.rule_id)),
            ("severity", s(&self.severity)),
            ("message", s(&self.message)),
            (
                "location",
                obj(vec![
                    ("file", s(&self.location.file)),
                    ("startLine", n(self.location.start_line)),
                    ("endLine", n(self.location.end_line)),
                ]),
            ),
            ("evidence", self.evidence.clone()),
        ])
    }
}

/// Facts from their JS object form (test fixtures recorded from the reference, cached check results).
pub mod from_js {
    use super::*;
    use crate::js::Value;

    fn st(v: &Value, k: &str) -> String {
        v.as_object()
            .and_then(|o| o.get(k))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }
    fn num(v: &Value, k: &str) -> f64 {
        v.as_object()
            .and_then(|o| o.get(k))
            .and_then(Value::as_f64)
            .unwrap_or_default()
    }
    fn bool_(v: &Value, k: &str) -> bool {
        matches!(
            v.as_object().and_then(|o| o.get(k)),
            Some(Value::Bool(true))
        )
    }
    fn sub<'a>(v: &'a Value, k: &str) -> &'a Value {
        v.as_object().and_then(|o| o.get(k)).unwrap_or(&Value::Null)
    }
    fn list(v: &Value, k: &str) -> Vec<String> {
        sub(v, k)
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn provenance(v: &Value) -> Provenance {
        Provenance {
            source: st(v, "source"),
            file: st(v, "file"),
            start_line: num(v, "startLine") as i64,
            end_line: num(v, "endLine") as i64,
            confidence: num(v, "confidence"),
            detail: st(v, "detail"),
        }
    }
    pub fn range(v: &Value) -> Range {
        Range {
            start_line: num(v, "startLine") as i64,
            start_col: num(v, "startCol") as i64,
            end_line: num(v, "endLine") as i64,
            end_col: num(v, "endCol") as i64,
        }
    }
    pub fn finding(v: &Value) -> FindingFact {
        let l = sub(v, "location");
        FindingFact {
            id: st(v, "id"),
            rule_id: st(v, "ruleId"),
            severity: st(v, "severity"),
            message: st(v, "message"),
            location: Location {
                file: st(l, "file"),
                start_line: num(l, "startLine") as i64,
                end_line: num(l, "endLine") as i64,
            },
            evidence: sub(v, "evidence").clone(),
        }
    }
    pub fn symbol(v: &Value) -> SymbolFact {
        SymbolFact {
            id: st(v, "id"),
            kind: st(v, "kind"),
            name: st(v, "name"),
            file: st(v, "file"),
            range: range(sub(v, "range")),
            exported: bool_(v, "exported"),
            signature: st(v, "signature"),
            body_hash: st(v, "bodyHash"),
            decorators: list(v, "decorators"),
            concealed: String::new(),
        }
    }
    pub fn effect(v: &Value) -> EffectFact {
        EffectFact {
            symbol_id: st(v, "symbolId"),
            kind: st(v, "kind"),
            target: st(v, "target"),
            operation: st(v, "operation"),
            idempotent: bool_(v, "idempotent"),
            columns: list(v, "columns"),
            call_site: range(sub(v, "callSite")),
            provenance: provenance(sub(v, "provenance")),
        }
    }
    pub fn entry_point(v: &Value) -> EntryPointFact {
        EntryPointFact {
            symbol_id: st(v, "symbolId"),
            kind: st(v, "kind"),
            retryable: bool_(v, "retryable"),
            detail: st(v, "detail"),
            provenance: provenance(sub(v, "provenance")),
        }
    }
    pub fn edge(v: &Value) -> EdgeFact {
        let dt = sub(v, "dependencyTypes");
        EdgeFact {
            from_id: st(v, "fromId"),
            to_id: st(v, "toId"),
            kind: st(v, "kind"),
            dependency_types: if matches!(dt, Value::Null) {
                None
            } else {
                Some(list(v, "dependencyTypes"))
            },
            provenance: provenance(sub(v, "provenance")),
        }
    }
}
