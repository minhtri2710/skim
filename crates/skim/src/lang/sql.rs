//! SQL statements an application runs or a .sql file declares (src/lang/sql.ts), over sqlparser 0.64 whose AST is
//! read as the JSON the reference's wasm build of the same parser returned (absent optional fields, key order kept).

use std::collections::HashSet;
use std::sync::LazyLock;

use sqlparser::dialect::dialect_from_str;
use sqlparser::parser::Parser;

use skim_core::js::{self, Object, Value};
use skim_core::jsre::JsRegex;
use skim_core::model::{
    EffectFact, MODULE_NAME, Provenance, Range, SymbolFact, module_id, sha256, symbol_id,
};

/// How one call or statement is classified as a side effect (SinkMatch of src/extract/catalog.ts).
#[derive(Clone, Debug, PartialEq)]
pub struct SinkMatch {
    pub kind: String,
    pub operation: String,
    pub idempotent: bool,
    /// Table or view as written, unquoted; "?" when not static.
    pub target: String,
    /// 1 when the statement is parsed and its table static, 0.5 otherwise.
    pub confidence: f64,
    /// Lowercased columns a SQL INSERT sets from bind parameters in every row.
    pub columns: Vec<String>,
}

/// Dialects tried in order: the first that parses a text wins.
pub const DIALECTS: [&str; 14] = [
    "generic",
    "postgresql",
    "mysql",
    "sqlite",
    "mssql",
    "snowflake",
    "bigquery",
    "duckdb",
    "clickhouse",
    "redshift",
    "databricks",
    "hive",
    "oracle",
    "ansi",
];
const HOLE: &str = "__skim_hole_";
static PYFORMAT: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"%(\(\w+\))?s", "").unwrap());
static NO_EFFECT: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"^(Set\w*|Show\w*|Savepoint|ReleaseSavepoint|Use|Explain\w*|Comment)$",
        "",
    )
    .unwrap()
});
static DOLLAR_TAG: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^\$[A-Za-z_]*\$", "").unwrap());
static TABLE_KEY: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^(primary|unique)\((.+)\)$", "").unwrap());
const MAX_SQL_BYTES: usize = 1_000_000;

fn dynamic() -> SinkMatch {
    SinkMatch {
        kind: "db-write".into(),
        operation: "dynamic".into(),
        idempotent: false,
        target: "?".into(),
        columns: vec![],
        confidence: 0.5,
    }
}
fn unparsed() -> SinkMatch {
    SinkMatch {
        kind: "db-write".into(),
        operation: "unparsed".into(),
        idempotent: false,
        target: "?".into(),
        columns: vec![],
        confidence: 0.5,
    }
}

/// serde JSON as the wasm build handed it to JS: optional fields that are None are absent.
fn to_js(v: serde_json::Value) -> Value {
    match v {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Bool(b),
        serde_json::Value::Number(n) => Value::Number(n.as_f64().unwrap_or(f64::NAN)),
        serde_json::Value::String(s) => Value::String(s),
        serde_json::Value::Array(a) => Value::Array(a.into_iter().map(to_js).collect()),
        serde_json::Value::Object(o) => Value::Object(
            o.into_iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k, to_js(v)))
                .collect(),
        ),
    }
}

/// Statements of text in the first dialect that parses it, or None. Parser errors quote the text: dropped.
fn parse(text: &str) -> Option<(&'static str, Vec<Value>)> {
    for d in DIALECTS {
        let dialect = dialect_from_str(d).unwrap();
        let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Parser::parse_sql(dialect.as_ref(), text)
                .ok()
                .and_then(|s| serde_json::to_value(&s).ok())
        }));
        if let Ok(Some(serde_json::Value::Array(stmts))) = parsed {
            return Some((d, stmts.into_iter().map(to_js).collect()));
        }
    }
    None
}

fn obj(x: Option<&Value>) -> Option<&Object> {
    x.and_then(Value::as_object)
}
fn list(x: Option<&Value>) -> &[Value] {
    x.and_then(Value::as_array).unwrap_or(&[])
}
fn ident(x: Option<&Value>) -> Option<String> {
    obj(x)
        .and_then(|o| o.get("value"))
        .and_then(Value::as_str)
        .map(str::to_string)
}
fn is_true(x: Option<&Value>) -> bool {
    x == Some(&Value::Bool(true))
}
fn first_entry(o: &Object) -> Option<(String, &Value)> {
    o.iter().next()
}

/// "s.orders" from an object name, its parts unquoted; None when it is not a plain name.
fn name_of(x: Option<&Value>) -> Option<String> {
    let parts: Vec<Option<String>> = list(x)
        .iter()
        .map(|p| {
            ident(match obj(Some(p)).and_then(|o| o.get("Identifier")) {
                Some(i) if i.as_object().is_some() => Some(i),
                _ => Some(p),
            })
        })
        .collect();
    if parts.is_empty() || parts.iter().any(Option::is_none) {
        return None;
    }
    Some(
        parts
            .into_iter()
            .map(Option::unwrap)
            .collect::<Vec<_>>()
            .join("."),
    )
}

fn key_column(x: &Value) -> Option<String> {
    let expr = obj(Some(x))
        .and_then(|o| obj(o.get("column")))
        .and_then(|c| c.get("expr"));
    let id = obj(expr)
        .and_then(|e| e.get("Identifier"))
        .filter(|i| i.as_object().is_some())?;
    ident(Some(id)).map(|s| js::to_lower(&s))
}

fn is_dynamic(name: &str) -> bool {
    name.contains(HOLE)
}

struct Relation<'a> {
    name: String,
    alias: Option<String>,
    node: &'a Value,
}

fn cte_name(c: &Value) -> Option<String> {
    let alias = obj(Some(c)).and_then(|o| obj(o.get("alias")))?;
    ident(alias.get("name")).map(|s| js::to_lower(&s))
}

fn with_clause<'a>(
    q: &'a Object,
    scope: &HashSet<String>,
    out: &mut Vec<Relation<'a>>,
) -> HashSet<String> {
    let w = obj(q.get("with"));
    let ctes = w.map(|w| list(w.get("cte_tables"))).unwrap_or(&[]);
    let mut inner = scope.clone();
    if w.is_some_and(|w| is_true(w.get("recursive"))) {
        for c in ctes {
            inner.insert(cte_name(c).unwrap_or_default());
        }
    }
    for c in ctes {
        relations(obj(Some(c)).and_then(|o| o.get("query")), &inner, &[], out);
        inner.insert(cte_name(c).unwrap_or_default());
    }
    inner
}

fn relations<'a>(
    node: Option<&'a Value>,
    scope: &HashSet<String>,
    skip: &[*const Value],
    out: &mut Vec<Relation<'a>>,
) {
    let Some(node) = node else { return };
    if let Value::Array(a) = node {
        for c in a {
            relations(Some(c), scope, skip, out);
        }
        return;
    }
    let Some(o) = node.as_object() else { return };
    if skip.contains(&(node as *const Value)) {
        return;
    }
    if o.contains_key("body") && obj(o.get("with")).is_some() {
        let inner = with_clause(o, scope, out);
        for (k, v) in o.iter() {
            if k != "with" {
                relations(Some(v), &inner, skip, out);
            }
        }
        return;
    }
    if let Some(t) = obj(o.get("Table"))
        && matches!(t.get("name"), Some(Value::Array(_)))
        && !t.contains_key("args")
    {
        if let Some(name) = name_of(t.get("name"))
            && (name.contains('.') || !scope.contains(&js::to_lower(&name)))
        {
            out.push(Relation {
                name,
                alias: obj(t.get("alias")).and_then(|a| ident(a.get("name"))),
                node,
            });
        }
        return;
    }
    for (_, v) in o.iter() {
        relations(Some(v), scope, skip, out);
    }
}

fn effect(
    kind: &'static str,
    operation: &str,
    idempotent: bool,
    name: Option<String>,
    columns: Vec<String>,
) -> SinkMatch {
    match name {
        Some(n) if !is_dynamic(&n) => SinkMatch {
            kind: kind.into(),
            operation: operation.into(),
            idempotent,
            target: n,
            columns,
            confidence: 1.0,
        },
        _ => SinkMatch {
            kind: kind.into(),
            operation: operation.into(),
            idempotent,
            target: "?".into(),
            columns,
            confidence: 0.5,
        },
    }
}

fn reads(rels: &[Relation]) -> Vec<SinkMatch> {
    rels.iter()
        .map(|r| effect("db-read", "select", true, Some(r.name.clone()), vec![]))
        .collect()
}

/// A key of a table: its primary key or a unique constraint or index, by lowercased columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableKey {
    pub primary: bool,
    pub columns: Vec<String>,
}

#[derive(Clone, Debug)]
struct Definition {
    kind: &'static str,
    name: String,
    columns: Vec<String>,
    keys: Vec<TableKey>,
    creates: bool,
}

struct Analysis {
    effects: Vec<SinkMatch>,
    defines: Option<Definition>,
}

fn keys_of_constraint(c: Option<&Value>) -> Vec<TableKey> {
    let Some(o) = obj(c) else { return vec![] };
    let Some((kind, body)) = first_entry(o) else {
        return vec![];
    };
    let Some(body) = body.as_object() else {
        return vec![];
    };
    if kind != "Unique" && kind != "PrimaryKey" {
        return vec![];
    }
    let columns: Vec<Option<String>> = list(body.get("columns")).iter().map(key_column).collect();
    if !columns.is_empty() && columns.iter().all(Option::is_some) {
        vec![TableKey {
            primary: kind == "PrimaryKey",
            columns: columns.into_iter().map(Option::unwrap).collect(),
        }]
    } else {
        vec![]
    }
}

fn definition(
    name: Option<String>,
    kind: &'static str,
    columns: Vec<String>,
    keys: Vec<TableKey>,
    creates: bool,
) -> Option<Definition> {
    match name {
        Some(n) if !is_dynamic(&n) => Some(Definition {
            kind,
            name: n,
            columns,
            keys,
            creates,
        }),
        _ => None,
    }
}

fn create_table(b: &Object) -> Analysis {
    let name = name_of(b.get("name"));
    let mut columns = Vec::new();
    let mut keys = Vec::new();
    for col in list(b.get("columns")) {
        let Some(c) = col.as_object() else { continue };
        let Some(column) = ident(c.get("name")).map(|s| js::to_lower(&s)) else {
            continue;
        };
        columns.push(column.clone());
        for o in list(c.get("options")) {
            let opt = obj(Some(o)).and_then(|o| obj(o.get("option")));
            if opt.is_some_and(|x| obj(x.get("PrimaryKey")).is_some()) {
                keys.push(TableKey {
                    primary: true,
                    columns: vec![column.clone()],
                });
            }
            if opt.is_some_and(|x| obj(x.get("Unique")).is_some()) {
                keys.push(TableKey {
                    primary: false,
                    columns: vec![column.clone()],
                });
            }
        }
    }
    for c in list(b.get("constraints")) {
        keys.extend(keys_of_constraint(Some(c)));
    }
    let ddl = effect(
        "db-write",
        "ddl",
        is_true(b.get("if_not_exists")) || is_true(b.get("or_replace")),
        name.clone(),
        vec![],
    );
    let mut rels = Vec::new();
    relations(b.get("query"), &HashSet::new(), &[], &mut rels);
    let mut effects = vec![ddl];
    effects.extend(reads(&rels));
    Analysis {
        effects,
        defines: definition(name, "table", columns, keys, true),
    }
}

fn is_parameter(x: Option<&Value>) -> bool {
    obj(x)
        .and_then(|o| obj(o.get("Value")))
        .and_then(|v| obj(v.get("value")))
        .is_some_and(|v| v.contains_key("Placeholder"))
}

fn placeholder(x: Option<&Value>) -> Option<&str> {
    obj(x)
        .and_then(|o| obj(o.get("Value")))
        .and_then(|v| obj(v.get("value")))
        .and_then(|v| v.get("Placeholder"))
        .and_then(Value::as_str)
}

/// Columns a single-row INSERT sets from placeholders, in the order their values are bound: numbered placeholders
/// ($2, $1) by number, others by position. Several rows list each column once for many values.
fn bound_columns(b: &Object) -> Vec<String> {
    let columns: Vec<Option<String>> = list(b.get("columns"))
        .iter()
        .map(|c| name_of(Some(c)).map(|s| js::to_lower(&s)))
        .collect();
    let body = obj(b.get("source"))
        .and_then(|s| obj(s.get("body")))
        .and_then(|b| b.get("Values"));
    let rows: Vec<&[Value]> = match obj(body) {
        Some(v) => list(v.get("rows"))
            .iter()
            .map(|r| {
                list(if r.as_object().is_some() {
                    r.as_object().unwrap().get("content")
                } else {
                    Some(r)
                })
            })
            .collect(),
        None => vec![],
    };
    if rows.is_empty() {
        return vec![];
    }
    let mut bound: Vec<(String, Option<usize>)> = columns
        .into_iter()
        .enumerate()
        .filter_map(|(i, c)| {
            c.filter(|_| rows.iter().all(|r| is_parameter(r.get(i))))
                .map(|c| {
                    let number = placeholder(rows[0].get(i))
                        .and_then(|p| p.strip_prefix('$'))
                        .and_then(|n| n.parse().ok());
                    (c, number)
                })
        })
        .collect();
    if rows.len() == 1 && bound.iter().all(|(_, n)| n.is_some()) {
        bound.sort_by_key(|(_, n)| *n);
    }
    bound.into_iter().map(|(c, _)| c).collect()
}

fn insert(b: &Object, scope: &HashSet<String>, node: &Value) -> Vec<SinkMatch> {
    let table = obj(b.get("table")).and_then(|t| t.get("TableName"));
    let upsert = is_true(b.get("ignore"))
        || b.get("or").and_then(Value::as_str) == Some("Ignore")
        || b.get("or").and_then(Value::as_str) == Some("Replace")
        || is_true(b.get("replace_into"))
        || obj(b.get("on")).is_some();
    let mut out = vec![effect(
        "db-write",
        if upsert { "upsert" } else { "insert" },
        upsert,
        name_of(table),
        bound_columns(b),
    )];
    let mut rels = Vec::new();
    relations(Some(node), scope, &[], &mut rels);
    out.extend(reads(&rels));
    out
}

fn update(b: &Object, scope: &HashSet<String>, node: &Value) -> Vec<SinkMatch> {
    let target = obj(b.get("table"))
        .and_then(|t| t.get("relation"))
        .filter(|r| r.as_object().is_some());
    let name = target
        .and_then(|t| obj(t.as_object().unwrap().get("Table")))
        .and_then(|t| name_of(t.get("name")));
    let mut out = vec![effect("db-write", "update", false, name, vec![])];
    let skip: Vec<*const Value> = target.map(|t| t as *const Value).into_iter().collect();
    let mut rels = Vec::new();
    relations(Some(node), scope, &skip, &mut rels);
    out.extend(reads(&rels));
    out
}

fn del(b: &Object, scope: &HashSet<String>, node: &Value) -> Vec<SinkMatch> {
    let from = list(obj(b.get("from")).and_then(|f| f.iter().next().map(|(_, v)| v)));
    let mut all = Vec::new();
    for f in from {
        relations(Some(f), scope, &[], &mut all);
    }
    let named: Vec<Option<String>> = list(b.get("tables"))
        .iter()
        .map(|t| name_of(Some(t)))
        .collect();
    let first = from
        .first()
        .and_then(Value::as_object)
        .and_then(|f| f.get("relation"));
    let targets: Vec<Option<&Relation>> = if !named.is_empty() {
        named
            .iter()
            .map(|n| {
                all.iter().find(|r| {
                    n.is_some() && (r.alias.as_ref() == n.as_ref() || Some(&r.name) == n.as_ref())
                })
            })
            .collect()
    } else {
        vec![
            all.iter()
                .find(|r| first.is_some_and(|f| std::ptr::eq(r.node, f))),
        ]
    };
    let skip: Vec<*const Value> = targets
        .iter()
        .flatten()
        .map(|t| t.node as *const Value)
        .collect();
    let mut out: Vec<SinkMatch> = targets
        .iter()
        .enumerate()
        .map(|(i, t)| {
            effect(
                "db-write",
                "delete",
                true,
                t.map(|t| t.name.clone())
                    .or_else(|| named.get(i).cloned().flatten()),
                vec![],
            )
        })
        .collect();
    let mut rels = Vec::new();
    relations(Some(node), scope, &skip, &mut rels);
    out.extend(reads(&rels));
    out
}

fn merge(b: &Object, scope: &HashSet<String>, node: &Value) -> Vec<SinkMatch> {
    let target = b.get("table").filter(|t| t.as_object().is_some());
    let name = target
        .and_then(|t| obj(t.as_object().unwrap().get("Table")))
        .and_then(|t| name_of(t.get("name")));
    let mut out = vec![effect("db-write", "upsert", true, name, vec![])];
    let skip: Vec<*const Value> = target.map(|t| t as *const Value).into_iter().collect();
    let mut rels = Vec::new();
    relations(Some(node), scope, &skip, &mut rels);
    out.extend(reads(&rels));
    out
}

fn control(operation: &str) -> SinkMatch {
    SinkMatch {
        kind: "db-write".into(),
        operation: operation.into(),
        idempotent: true,
        target: "?".into(),
        columns: vec![],
        confidence: 1.0,
    }
}

fn only(effects: Vec<SinkMatch>) -> Analysis {
    Analysis {
        effects,
        defines: None,
    }
}

static EMPTY: LazyLock<Value> = LazyLock::new(|| Value::Object(Object::new()));

fn analyze(stmt: &Value, scope: &HashSet<String>) -> Analysis {
    let (variant, body): (String, Option<&Value>) = match stmt.as_object() {
        Some(o) => first_entry(o)
            .map(|(k, v)| (k, Some(v)))
            .unwrap_or((String::new(), None)),
        None => (js::to_display(stmt), None),
    };
    let node: &Value = body.filter(|b| b.as_object().is_some()).unwrap_or(&EMPTY);
    let b = node.as_object().unwrap();
    match variant.as_str() {
        "Query" => {
            let mut ctes = Vec::new();
            let inner = with_clause(b, scope, &mut ctes);
            let dml = obj(b.get("body")).and_then(first_entry);
            if let Some((k, v)) = &dml
                && ["Insert", "Update", "Delete", "Merge"].contains(&k.as_str())
            {
                let mut e = analyze(v, &inner).effects;
                e.extend(reads(&ctes));
                return only(e);
            }
            let rest = Value::Object(
                b.iter()
                    .filter(|(k, _)| k != "with")
                    .map(|(k, v)| (k, v.clone()))
                    .collect(),
            );
            let mut rels: Vec<Relation> = ctes;
            let mut more = Vec::new();
            relations(Some(&rest), &inner, &[], &mut more);
            let more: Vec<(String, Option<String>)> =
                more.into_iter().map(|r| (r.name, r.alias)).collect();
            let mut out = reads(&rels);
            out.extend(
                more.into_iter()
                    .map(|(n, _)| effect("db-read", "select", true, Some(n), vec![])),
            );
            rels.clear();
            if out.is_empty() {
                let mut e = effect("db-read", "select", true, None, vec![]);
                e.confidence = 1.0;
                out.push(e);
            }
            only(out)
        }
        "Insert" => only(insert(b, scope, node)),
        "Update" => only(update(b, scope, node)),
        "Delete" => only(del(b, scope, node)),
        "Merge" => only(merge(b, scope, node)),
        "CreateTable" => create_table(b),
        "CreateView" => {
            let name = name_of(b.get("name"));
            let ddl = effect(
                "db-write",
                "ddl",
                is_true(b.get("or_replace")) || is_true(b.get("if_not_exists")),
                name.clone(),
                vec![],
            );
            let mut rels = Vec::new();
            relations(b.get("query"), &HashSet::new(), &[], &mut rels);
            let mut effects = vec![ddl];
            effects.extend(reads(&rels));
            Analysis {
                effects,
                defines: definition(name, "view", vec![], vec![], true),
            }
        }
        "CreateIndex" => {
            let name = name_of(b.get("table_name"));
            let columns: Vec<Option<String>> =
                list(b.get("columns")).iter().map(key_column).collect();
            let keys = if is_true(b.get("unique"))
                && !columns.is_empty()
                && columns.iter().all(Option::is_some)
            {
                vec![TableKey {
                    primary: false,
                    columns: columns.into_iter().map(Option::unwrap).collect(),
                }]
            } else {
                vec![]
            };
            Analysis {
                effects: vec![effect(
                    "db-write",
                    "ddl",
                    is_true(b.get("if_not_exists")),
                    name.clone(),
                    vec![],
                )],
                defines: definition(name, "table", vec![], keys, false),
            }
        }
        "AlterTable" => {
            let name = name_of(b.get("name"));
            let keys = list(b.get("operations")).iter().flat_map(|o| {
                match obj(Some(o)).and_then(|o| obj(o.get("AddConstraint"))) {
                    Some(a) => keys_of_constraint(a.get("constraint")),
                    None => vec![],
                }
            });
            let keys: Vec<TableKey> = keys.collect();
            Analysis {
                effects: vec![effect("db-write", "ddl", false, name.clone(), vec![])],
                defines: definition(name, "table", vec![], keys, false),
            }
        }
        "Drop" => only(
            list(b.get("names"))
                .iter()
                .map(|n| {
                    effect(
                        "db-write",
                        "ddl",
                        is_true(b.get("if_exists")),
                        name_of(Some(n)),
                        vec![],
                    )
                })
                .collect(),
        ),
        "Truncate" => only(
            list(b.get("table_names"))
                .iter()
                .map(|t| {
                    effect(
                        "db-write",
                        "truncate",
                        true,
                        obj(Some(t)).and_then(|t| name_of(t.get("name"))),
                        vec![],
                    )
                })
                .collect(),
        ),
        "StartTransaction" => only(vec![control("begin")]),
        "Commit" => only(vec![control("commit")]),
        "Rollback" => only(vec![control(if obj(b.get("savepoint")).is_some() {
            "rollback-to-savepoint"
        } else {
            "rollback"
        })]),
        v => {
            if NO_EFFECT.test(v) {
                return only(vec![]);
            }
            let mut e = effect(
                "db-write",
                &js::to_lower(v),
                false,
                name_of(b.get("name")),
                vec![],
            );
            e.confidence = 0.5;
            only(vec![e])
        }
    }
}

fn unique(effects: Vec<SinkMatch>) -> Vec<SinkMatch> {
    let mut seen = HashSet::new();
    effects
        .into_iter()
        .filter(|e| seen.insert(format!("{}\0{}\0{}", e.kind, e.operation, e.target)))
        .collect()
}

/// Effects of a statement an application passes to a database call (see the reference): pieces are the static
/// parts of the text with a run-time value between each two; None is text with no static part.
pub fn classify_sql(pieces: Option<&[String]>) -> Vec<SinkMatch> {
    let Some(pieces) = pieces.filter(|p| !p.is_empty()) else {
        return vec![dynamic()];
    };
    let joined: String = pieces
        .iter()
        .enumerate()
        .map(|(i, p)| {
            if i == 0 {
                p.clone()
            } else {
                format!(" {HOLE}{i}__ {p}")
            }
        })
        .collect();
    let text = replace_all(&PYFORMAT, &joined, "?");
    match parse(&text) {
        None => vec![if pieces.len() > 1 {
            dynamic()
        } else {
            unparsed()
        }],
        Some((_, stmts)) => unique(
            stmts
                .iter()
                .flat_map(|s| analyze(s, &HashSet::new()).effects)
                .collect(),
        ),
    }
}

/// text.replace(re /g, with) for a replacement without $ patterns.
pub fn replace_all(re: &JsRegex, text: &str, with: &str) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut out: Vec<u16> = Vec::new();
    let mut last = 0;
    let mut at = 0;
    while let Some(m) = re.exec_at(text, at) {
        out.extend_from_slice(&units[last..m.start()]);
        out.extend(with.encode_utf16());
        last = m.end();
        at = if m.end() == m.start() {
            m.end() + 1
        } else {
            m.end()
        };
        if at > units.len() {
            break;
        }
    }
    out.extend_from_slice(&units[last.min(units.len())..]);
    String::from_utf16_lossy(&out)
}

struct Chunk {
    text: String,
    range: Range,
}

fn index_of(units: &[u16], pat: &[u16], from: usize) -> Option<usize> {
    if pat.is_empty() {
        return Some(from.min(units.len()));
    }
    (from..units.len().saturating_sub(pat.len() - 1)).find(|&i| units[i..].starts_with(pat))
}

fn is_space(u: u16) -> bool {
    char::from_u32(u as u32).is_some_and(js::is_js_whitespace)
}

/// Statements of a SQL file split at top-level semicolons (quotes, dollar bodies and comments skipped).
fn split_statements(text: &str) -> Vec<Chunk> {
    let t: Vec<u16> = text.encode_utf16().collect();
    let n = t.len();
    let mut out = Vec::new();
    let (mut line, mut col, mut i) = (1i64, 1i64, 0usize);
    let mut start: Option<(usize, i64, i64)> = None;
    let mut end = (1i64, 1i64);
    let advance = |to: usize, i: &mut usize, line: &mut i64, col: &mut i64| {
        while *i < to && *i < n {
            if t[*i] == b'\n' as u16 {
                *line += 1;
                *col = 1;
            } else {
                *col += 1;
            }
            *i += 1;
        }
    };
    let flush =
        |start: &mut Option<(usize, i64, i64)>, i: usize, end: (i64, i64), out: &mut Vec<Chunk>| {
            if let Some((at, l, c)) = start.take() {
                out.push(Chunk {
                    text: String::from_utf16_lossy(&t[at..i]),
                    range: Range {
                        start_line: l,
                        start_col: c,
                        end_line: end.0,
                        end_col: end.1,
                    },
                });
            }
        };
    let dash: Vec<u16> = "--".encode_utf16().collect();
    let open: Vec<u16> = "/*".encode_utf16().collect();
    let close: Vec<u16> = "*/".encode_utf16().collect();
    let nl = [b'\n' as u16];
    while i < n {
        let c = t[i];
        if t[i..].starts_with(&dash) {
            let to = index_of(&t, &nl, i).unwrap_or(n);
            advance(to, &mut i, &mut line, &mut col);
            continue;
        }
        if t[i..].starts_with(&open) {
            let to = index_of(&t, &close, i + 2).map_or(n, |x| x + 2);
            advance(to, &mut i, &mut line, &mut col);
            continue;
        }
        if is_space(c) {
            advance(i + 1, &mut i, &mut line, &mut col);
            continue;
        }
        if c == b';' as u16 {
            if start.is_some() {
                advance(i + 1, &mut i, &mut line, &mut col);
                end = (line, col);
                flush(&mut start, i, end, &mut out);
            } else {
                advance(i + 1, &mut i, &mut line, &mut col);
            }
            continue;
        }
        if start.is_none() {
            start = Some((i, line, col));
        }
        let mut to = i + 1;
        if c == b'\'' as u16 || c == b'"' as u16 || c == b'`' as u16 {
            while to < n && !(t[to] == c && t.get(to + 1) != Some(&c)) {
                to += if t[to] == c { 2 } else { 1 };
            }
            to = (to + 1).min(n);
        } else if c == b'$' as u16 {
            let head = String::from_utf16_lossy(&t[i..(i + 64).min(n)]);
            if let Some(m) = DOLLAR_TAG.exec(&head) {
                let tag: Vec<u16> = m.get(0).unwrap().encode_utf16().collect();
                to = index_of(&t, &tag, i + tag.len()).map_or(n, |x| x + tag.len());
            }
        }
        advance(to, &mut i, &mut line, &mut col);
        end = (line, col);
    }
    flush(&mut start, i, end, &mut out);
    out
}

/// Facts of a .sql file: its tables and views (with their keys), and the effects of its statements.
pub struct SqlFileFacts {
    pub symbols: Vec<SymbolFact>,
    pub effects: Vec<EffectFact>,
}

fn without_spans(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .filter(|(k, _)| k != "span")
                .map(|(k, v)| (k, without_spans(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(without_spans).collect()),
        other => other.clone(),
    }
}

fn key_text(k: &TableKey) -> String {
    format!(
        "{}({})",
        if k.primary { "primary" } else { "unique" },
        k.columns.join(",")
    )
}

/// Lines of text split at \n or \r\n: their count and the UTF-16 length of the last.
pub fn line_stats(text: &str) -> (i64, i64) {
    let lines: Vec<&str> = text.split('\n').collect();
    let last = lines.last().copied().unwrap_or("");
    (lines.len() as i64, js::utf16_len(last) as i64)
}

/// Facts of a SQL file (see the reference): tables and views as symbols of each file that creates or alters them,
/// effects of declarations on the declared symbol, others on the module.
pub fn sql_file_facts(file: &str, text: &str) -> SqlFileFacts {
    let mod_id = module_id(file);
    let mut effects: indexmap::IndexMap<String, EffectFact> = indexmap::IndexMap::new();
    let mut add_effect = |symbol: &str, e: &SinkMatch, range: Range, detail: &str| {
        let key = format!(
            "{symbol}|{}|{}|{}|{}|{}",
            range.start_line, range.start_col, e.kind, e.target, e.operation
        );
        if effects.contains_key(&key) {
            return;
        }
        effects.insert(
            key,
            EffectFact {
                symbol_id: symbol.to_string(),
                kind: e.kind.to_string(),
                target: e.target.clone(),
                operation: e.operation.clone(),
                idempotent: e.idempotent,
                columns: e.columns.clone(),
                call_site: range,
                provenance: Provenance {
                    source: "syntax".into(),
                    file: file.to_string(),
                    start_line: range.start_line,
                    end_line: range.end_line,
                    confidence: e.confidence,
                    detail: detail.to_string(),
                },
            },
        );
    };
    struct Def {
        def: Definition,
        range: Range,
        bodies: Vec<String>,
    }
    let mut defs: indexmap::IndexMap<String, Def> = indexmap::IndexMap::new();
    if text.len() > MAX_SQL_BYTES {
        let mut e = unparsed();
        e.operation = "skipped".into();
        add_effect(
            &mod_id,
            &e,
            Range {
                start_line: 1,
                start_col: 1,
                end_line: 1,
                end_col: 1,
            },
            &format!("sql: files over {MAX_SQL_BYTES} bytes are not parsed"),
        );
    } else {
        let chunks = split_statements(text);
        let whole = if chunks.is_empty() { None } else { parse(text) };
        let parsed: Vec<(Option<Value>, Range, &str)> = match whole {
            Some((d, stmts)) if stmts.len() == chunks.len() => stmts
                .into_iter()
                .zip(&chunks)
                .map(|(s, c)| (Some(s), c.range, d))
                .collect(),
            _ => chunks
                .iter()
                .map(|c| match parse(&c.text) {
                    Some((d, mut s)) if s.len() == 1 => (Some(s.remove(0)), c.range, d),
                    Some((d, _)) => (None, c.range, d),
                    None => (None, c.range, ""),
                })
                .collect(),
        };
        for (stmt, range, dialect) in parsed {
            let Some(stmt) = stmt else {
                add_effect(
                    &mod_id,
                    &unparsed(),
                    range,
                    "sql: no supported dialect parses this statement",
                );
                continue;
            };
            let a = analyze(&stmt, &HashSet::new());
            let mut owner = mod_id.clone();
            if let Some(d) = a.defines {
                let key = js::to_lower(&d.name);
                let body = without_spans(&stmt).to_json();
                match defs.get_mut(&key) {
                    None => {
                        defs.insert(
                            key.clone(),
                            Def {
                                def: d,
                                range,
                                bodies: vec![body],
                            },
                        );
                    }
                    Some(prev) => {
                        let was_created = prev.def.creates;
                        if d.kind == "view" {
                            prev.def.kind = "view";
                        }
                        if prev.def.columns.is_empty() {
                            prev.def.columns = d.columns.clone();
                        }
                        prev.def.keys.extend(d.keys.iter().cloned());
                        prev.def.creates = was_created || d.creates;
                        prev.bodies.push(body);
                        if d.creates && !prev.def.creates {
                            prev.range = range;
                        }
                    }
                }
                owner = symbol_id(file, &defs[&key].def.name);
            }
            for e in &a.effects {
                add_effect(&owner, e, range, &format!("sql {dialect}"));
            }
        }
    }
    let (lines, last_len) = line_stats(text);
    let mut symbols = vec![SymbolFact {
        id: mod_id.clone(),
        kind: "module".into(),
        name: MODULE_NAME.into(),
        file: file.to_string(),
        range: Range {
            start_line: 1,
            start_col: 1,
            end_line: lines,
            end_col: last_len + 1,
        },
        exported: false,
        signature: String::new(),
        body_hash: String::new(),
        decorators: vec![],
        concealed: String::new(),
    }];
    for Def { def, range, bodies } in defs.into_values() {
        let mut decorators: Vec<String> = Vec::new();
        for k in &def.keys {
            let t = key_text(k);
            if !decorators.contains(&t) {
                decorators.push(t);
            }
        }
        symbols.push(SymbolFact {
            id: symbol_id(file, &def.name),
            kind: def.kind.into(),
            name: def.name.rsplit('.').next().unwrap_or(&def.name).to_string(),
            file: file.to_string(),
            range,
            exported: true,
            signature: format!(
                "{} {}{}",
                def.kind,
                def.name,
                if def.columns.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", def.columns.join(", "))
                }
            ),
            body_hash: sha256(&bodies.join("\n")),
            decorators,
            concealed: String::new(),
        });
    }
    SqlFileFacts {
        symbols,
        effects: effects.into_values().collect(),
    }
}

/// Keys of a table symbol, from its decorators.
pub fn table_keys(s: &SymbolFact) -> Vec<TableKey> {
    s.decorators
        .iter()
        .filter_map(|d| {
            TABLE_KEY.exec(d).map(|m| TableKey {
                primary: m.get(1).as_deref() == Some("primary"),
                columns: m.get(2).unwrap().split(',').map(str::to_string).collect(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn effect_js(e: &SinkMatch) -> String {
        let cols: Vec<String> = e.columns.iter().map(|c| js::quote(c)).collect();
        format!(
            r#"{{"kind":{},"operation":{},"idempotent":{},"target":{},"columns":[{}],"confidence":{}}}"#,
            js::quote(&e.kind),
            js::quote(&e.operation),
            e.idempotent,
            js::quote(&e.target),
            cols.join(","),
            js::number_to_string(e.confidence)
        )
    }

    /// Normalizes the reference's effect objects (whose key order varies with the literal they spread) to one order.
    fn norm_effect(v: &Value) -> String {
        let o = v.as_object().unwrap();
        let g = |k: &str| o.get(k).unwrap().to_json();
        format!(
            r#"{{"kind":{},"operation":{},"idempotent":{},"target":{},"columns":{},"confidence":{}}}"#,
            g("kind"),
            g("operation"),
            g("idempotent"),
            g("target"),
            g("columns"),
            g("confidence")
        )
    }

    /// classifySql and sqlFileFacts against the reference on the gate's 220-statement corpus plus edge cases
    /// (tests/fixtures/sql.json).
    #[test]
    fn sql_matches_reference() {
        let f = js::parse_json(include_str!("../../tests/fixtures/sql.json")).unwrap();
        let f = f.as_object().unwrap();
        let mut failures = Vec::new();
        for c in f.get("classify").unwrap().as_array().unwrap() {
            let c = c.as_object().unwrap();
            let pieces: Option<Vec<String>> = c
                .get("pieces")
                .unwrap()
                .as_array()
                .map(|a| a.iter().map(|p| p.as_str().unwrap().to_string()).collect());
            let got: Vec<String> = classify_sql(pieces.as_deref())
                .iter()
                .map(effect_js)
                .collect();
            let want: Vec<String> = c
                .get("out")
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .map(norm_effect)
                .collect();
            if got != want {
                failures.push(format!(
                    "classify {:?}
 want {want:?}
  got {got:?}",
                    pieces
                ));
            }
        }
        for c in f.get("files").unwrap().as_array().unwrap() {
            let c = c.as_object().unwrap();
            let text = c.get("text").unwrap().as_str().unwrap();
            let want = c.get("out").unwrap().as_object().unwrap();
            let file = want.get("symbols").unwrap().as_array().unwrap()[0]
                .as_object()
                .unwrap()
                .get("file")
                .unwrap()
                .as_str()
                .unwrap()
                .to_string();
            let got = sql_file_facts(&file, text);
            let gs: Vec<String> = got.symbols.iter().map(|s| s.to_js().to_json()).collect();
            let ws: Vec<String> = want
                .get("symbols")
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.to_json())
                .collect();
            let ge: Vec<String> = got.effects.iter().map(|e| e.to_js().to_json()).collect();
            let we: Vec<String> = want
                .get("effects")
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .map(|e| skim_core::model::from_js::effect(e).to_js().to_json())
                .collect();
            if gs != ws || ge != we {
                failures.push(format!(
                    "file {text:?}
 want {ws:?} {we:?}
  got {gs:?} {ge:?}"
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "{} failures
{}",
            failures.len(),
            failures.iter().take(6).cloned().collect::<Vec<_>>().join(
                "
"
            )
        );
    }
}
