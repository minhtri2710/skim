//! yaml 2.9.1 toJS: Document.toJS, Node.toJSON with and without a context, aliases, merge keys and key stringification.

use std::collections::HashMap;

use super::node::*;
use super::stringify;
use crate::js::{self, Object, Value};

/// A thrown Error or ReferenceError: `${name}: ${message}` is what callers print via err.message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thrown(pub String);

#[derive(Clone)]
enum Res {
    Pending,
    InProgress { array: bool },
    Done(Value),
}

struct Data {
    alias_count: f64,
    count: f64,
    res: Res,
}

pub struct Ctx<'d> {
    doc: &'d Document,
    /// Anchored nodes by id, in insertion order (Map key order).
    anchors: HashMap<usize, Data>,
    anchor_order: Vec<usize>,
    map_key_warned: bool,
    max_alias_count: f64,
    pub warnings: Vec<String>,
    /// Anchored and alias nodes in visit order (Alias.resolve's aliasResolveCache).
    nodes: Vec<&'d Node>,
}

/// A JS container being built: plain object, Map, or Set.
enum Target {
    Obj(Object),
    Map(Vec<(Value, Value)>),
    Set(Vec<Value>),
}

impl<'d> Ctx<'d> {
    fn new(doc: &'d Document, max_alias_count: f64) -> Self {
        let nodes = doc
            .nodes()
            .into_iter()
            .filter(|n| n.is_alias() || n.has_anchor())
            .collect();
        Ctx {
            doc,
            anchors: HashMap::new(),
            anchor_order: Vec::new(),
            map_key_warned: false,
            max_alias_count,
            warnings: Vec::new(),
            nodes,
        }
    }

    fn set_anchor(&mut self, id: usize, data: Data) {
        if self.anchors.insert(id, data).is_none() {
            self.anchor_order.push(id);
        }
    }
}

/// Document.toJS({ maxAliasCount }): the document's JS value and the process warnings it emitted.
pub fn document_to_js(
    doc: &Document,
    max_alias_count: f64,
) -> Result<(Value, Vec<String>), Thrown> {
    let mut ctx = Ctx::new(doc, max_alias_count);
    let v = match &doc.contents {
        Some(n) => to_js(n, &mut ctx)?,
        None => Value::Null,
    };
    Ok((v, ctx.warnings))
}

fn sval_to_value(v: &SVal) -> Value {
    match v {
        SVal::Null => Value::Null,
        SVal::Bool(b) => Value::Bool(*b),
        SVal::Num(n) => Value::Number(*n),
        SVal::Str(s) => Value::String(s.clone()),
        SVal::Bytes(b) => Value::Bytes(b.clone()),
        SVal::Date(t) => Value::Date(*t),
        SVal::Merge => Value::Symbol("<<".into()),
    }
}

/// toJS(node, arg, ctx)
fn to_js<'d>(node: &'d Node, ctx: &mut Ctx<'d>) -> Result<Value, Thrown> {
    if !node.has_anchor() {
        return to_json(node, ctx);
    }
    ctx.set_anchor(
        node.id,
        Data {
            alias_count: 0.0,
            count: 1.0,
            res: Res::Pending,
        },
    );
    let res = to_json(node, ctx)?;
    if let Some(d) = ctx.anchors.get_mut(&node.id)
        && !matches!(d.res, Res::Done(_))
    {
        d.res = Res::Done(res.clone());
    }
    Ok(res)
}

/// ctx.onCreate(res) for an anchored collection: aliases inside it see the container being built.
fn on_create(node: &Node, ctx: &mut Ctx, array: bool) {
    if node.has_anchor()
        && let Some(d) = ctx.anchors.get_mut(&node.id)
        && matches!(d.res, Res::Pending)
    {
        d.res = Res::InProgress { array };
    }
}

fn finish(node: &Node, ctx: &mut Ctx, v: &Value) {
    if node.has_anchor()
        && let Some(d) = ctx.anchors.get_mut(&node.id)
        && matches!(d.res, Res::InProgress { .. })
    {
        d.res = Res::Done(v.clone());
    }
}

/// node.toJSON(arg, ctx)
fn to_json<'d>(node: &'d Node, ctx: &mut Ctx<'d>) -> Result<Value, Thrown> {
    match &node.kind {
        Kind::Scalar(s) => Ok(sval_to_value(&s.value)),
        Kind::Alias(src) => {
            let found = resolve_alias(node, src, ctx)?;
            let Some(found) = found else {
                return Err(Thrown(format!(
                    "Unresolved alias (the anchor must be set before the alias): {src}"
                )));
            };
            match &ctx.anchors.get(&found.id).unwrap().res {
                Res::Done(v) => Ok(v.clone()),
                Res::InProgress { array } => Ok(if *array {
                    Value::Array(vec![Value::Circular])
                } else {
                    Value::Circular
                }),
                Res::Pending => Err(Thrown(
                    "This should not happen: Alias anchor was not resolved?".into(),
                )),
            }
        }
        Kind::Map { items, class, .. } => {
            let mut t = match class {
                MapClass::Set => Target::Set(Vec::new()),
                MapClass::Map => Target::Obj(Object::new()),
            };
            on_create(node, ctx, false);
            for p in items {
                add_pair(ctx, &mut t, p)?;
            }
            let v = match t {
                Target::Obj(o) => Value::Object(o),
                Target::Set(s) => Value::Set(s),
                Target::Map(m) => Value::Map(m),
            };
            finish(node, ctx, &v);
            Ok(v)
        }
        Kind::Seq { items, class, .. } => match class {
            SeqClass::OMap => {
                on_create(node, ctx, false);
                let mut m: Vec<(Value, Value)> = Vec::new();
                for it in items {
                    let (k, v) = match it {
                        Item::Pair(p) => {
                            let k = opt_to_js(p.key.as_ref(), ctx)?;
                            let v = opt_to_js(p.value.as_ref(), ctx)?;
                            (k, v)
                        }
                        Item::Node(n) => (to_js(n, ctx)?, Value::Null),
                    };
                    if m.iter().any(|(x, _)| same_value_zero(x, &k)) {
                        return Err(Thrown(
                            "Ordered maps must not include duplicate keys".into(),
                        ));
                    }
                    m.push((k, v));
                }
                let v = Value::Map(m);
                finish(node, ctx, &v);
                Ok(v)
            }
            SeqClass::Seq => {
                on_create(node, ctx, true);
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    out.push(match it {
                        Item::Node(n) => to_js(n, ctx)?,
                        Item::Pair(p) => {
                            let mut t = Target::Obj(Object::new());
                            add_pair(ctx, &mut t, p)?;
                            match t {
                                Target::Obj(o) => Value::Object(o),
                                _ => unreachable!(),
                            }
                        }
                    });
                }
                let v = Value::Array(out);
                finish(node, ctx, &v);
                Ok(v)
            }
        },
    }
}

fn opt_to_js<'d>(n: Option<&'d Node>, ctx: &mut Ctx<'d>) -> Result<Value, Thrown> {
    match n {
        Some(n) => to_js(n, ctx),
        None => Ok(Value::Null),
    }
}

/// Alias.resolve(doc, ctx) with alias counting.
fn resolve_alias<'d>(
    alias: &Node,
    src: &str,
    ctx: &mut Ctx<'d>,
) -> Result<Option<&'d Node>, Thrown> {
    if ctx.max_alias_count == 0.0 {
        return Err(Thrown("Alias resolution is disabled".into()));
    }
    let mut found: Option<&'d Node> = None;
    for n in &ctx.nodes {
        if n.id == alias.id && n.is_alias() {
            break;
        }
        if n.anchor.as_deref() == Some(src) {
            found = Some(n);
        }
    }
    let Some(f) = found else { return Ok(None) };
    if !ctx.anchors.contains_key(&f.id) {
        to_js(f, ctx)?;
    }
    if matches!(
        ctx.anchors.get(&f.id).map(|d| &d.res),
        None | Some(Res::Pending)
    ) {
        return Err(Thrown(
            "This should not happen: Alias anchor was not resolved?".into(),
        ));
    }
    if ctx.max_alias_count >= 0.0 {
        let ac = if ctx.anchors[&f.id].alias_count == 0.0 {
            Some(alias_count(ctx, f))
        } else {
            None
        };
        let d = ctx.anchors.get_mut(&f.id).unwrap();
        d.count += 1.0;
        if let Some(ac) = ac {
            d.alias_count = ac;
        }
        if d.count * d.alias_count > ctx.max_alias_count {
            return Err(Thrown(
                "Excessive alias count indicates a resource exhaustion attack".into(),
            ));
        }
    }
    Ok(Some(f))
}

/// The anchor a plain alias resolves to, without counting (Alias.resolve(doc)).
fn resolve_plain<'d>(alias: &Node, src: &str, ctx: &Ctx<'d>) -> Option<&'d Node> {
    let mut found = None;
    for n in &ctx.nodes {
        if n.id == alias.id && n.is_alias() {
            break;
        }
        if n.anchor.as_deref() == Some(src) {
            found = Some(*n);
        }
    }
    found
}

fn alias_count(ctx: &Ctx, node: &Node) -> f64 {
    match &node.kind {
        Kind::Alias(src) => {
            let Some(s) = resolve_plain(node, src, ctx) else {
                return 0.0;
            };
            match ctx.anchors.get(&s.id) {
                Some(d) => d.count * d.alias_count,
                None => 0.0,
            }
        }
        Kind::Map { items, .. } => items
            .iter()
            .map(|p| pair_alias_count(ctx, p))
            .fold(0.0, f64::max),
        Kind::Seq { items, .. } => items
            .iter()
            .map(|it| match it {
                Item::Node(n) => alias_count(ctx, n),
                Item::Pair(p) => pair_alias_count(ctx, p),
            })
            .fold(0.0, f64::max),
        Kind::Scalar(_) => 1.0,
    }
}

fn pair_alias_count(ctx: &Ctx, p: &Pair) -> f64 {
    let c = |n: Option<&Node>| n.map_or(1.0, |n| alias_count(ctx, n));
    c(p.key.as_ref()).max(c(p.value.as_ref()))
}

fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || (x.is_nan() && y.is_nan()),
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        _ => false,
    }
}

fn is_merge_key(ctx: &Ctx, key: &Node) -> bool {
    let Kind::Scalar(s) = &key.kind else {
        return false;
    };
    let plain = matches!(s.ty, None | Some(ScalarType::Plain));
    let identify = matches!(&s.value, SVal::Merge) || matches!(&s.value, SVal::Str(v) if v == "<<");
    plain && identify && ctx.doc.schema == SchemaName::Yaml11
}

/// The resolve(): `!!merge` scalars carry addToJSMap.
fn has_add_to_js_map(key: &Node) -> bool {
    matches!(
        &key.kind,
        Kind::Scalar(Scalar {
            value: SVal::Merge,
            ..
        })
    )
}

/// addPairToJSMap(ctx, map, pair)
fn add_pair<'d>(ctx: &mut Ctx<'d>, t: &mut Target, p: &'d Pair) -> Result<(), Thrown> {
    if let Some(k) = &p.key
        && (has_add_to_js_map(k) || is_merge_key(ctx, k))
    {
        return add_merge(ctx, t, p.value.as_ref());
    }
    let js_key = opt_to_js(p.key.as_ref(), ctx)?;
    match t {
        Target::Map(m) => {
            let v = opt_to_js(p.value.as_ref(), ctx)?;
            m.push((js_key, v));
        }
        Target::Set(s) => s.push(js_key),
        Target::Obj(o) => {
            let sk = stringify_key(ctx, p.key.as_ref(), &js_key)?;
            let v = opt_to_js(p.value.as_ref(), ctx)?;
            o.insert(sk, v);
        }
    }
    Ok(())
}

fn stringify_key<'d>(
    ctx: &mut Ctx<'d>,
    key: Option<&'d Node>,
    js_key: &Value,
) -> Result<String, Thrown> {
    match js_key {
        Value::Null => return Ok(String::new()),
        Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Symbol(_) => {
            return Ok(js::to_display(js_key));
        }
        _ => {}
    }
    let Some(key) = key else {
        return js_key.try_to_json().map_err(Thrown);
    };
    let anchors: Vec<String> = ctx
        .anchor_order
        .iter()
        .filter_map(|id| find_node(ctx.doc, *id))
        .filter_map(|n| n.anchor.clone())
        .collect();
    let str_key = stringify::stringify_key_node(ctx.doc, key, anchors).map_err(Thrown)?;
    if !ctx.map_key_warned {
        let mut json = js::quote(&str_key);
        if js::utf16_len(&json) > 40 {
            let u: Vec<u16> = json.encode_utf16().collect();
            json = format!("{}...\"", String::from_utf16_lossy(&u[..36]));
        }
        ctx.warnings.push(format!("Keys with collection values will be stringified due to JS Object restrictions: {json}. Set mapAsMap: true to use object keys."));
        ctx.map_key_warned = true;
    }
    Ok(str_key)
}

fn find_node(doc: &Document, id: usize) -> Option<&Node> {
    doc.nodes().into_iter().find(|n| n.id == id)
}

fn add_merge<'d>(ctx: &mut Ctx<'d>, t: &mut Target, value: Option<&'d Node>) -> Result<(), Thrown> {
    let source = resolve_alias_value(ctx, value)?;
    match source.map(|s| &s.kind) {
        Some(Kind::Seq { items, .. }) => {
            for it in items {
                match it {
                    Item::Node(n) => merge_value(ctx, t, Some(n))?,
                    Item::Pair(_) => {
                        return Err(Thrown("Merge sources must be maps or map aliases".into()));
                    }
                }
            }
        }
        _ => merge_value(ctx, t, source)?,
    }
    Ok(())
}

fn resolve_alias_value<'d>(
    ctx: &mut Ctx<'d>,
    value: Option<&'d Node>,
) -> Result<Option<&'d Node>, Thrown> {
    match value {
        Some(n) => match &n.kind {
            Kind::Alias(src) => resolve_alias(n, src, ctx),
            _ => Ok(Some(n)),
        },
        None => Ok(None),
    }
}

fn merge_value<'d>(
    ctx: &mut Ctx<'d>,
    t: &mut Target,
    value: Option<&'d Node>,
) -> Result<(), Thrown> {
    let source = resolve_alias_value(ctx, value)?;
    let Some(src) = source.filter(|s| s.is_map()) else {
        return Err(Thrown("Merge sources must be maps or map aliases".into()));
    };
    let Kind::Map { items, .. } = &src.kind else {
        unreachable!()
    };
    let mut m = Target::Map(Vec::new());
    for p in items {
        add_pair(ctx, &mut m, p)?;
    }
    let Target::Map(entries) = m else {
        unreachable!()
    };
    for (k, v) in entries {
        match t {
            Target::Map(mm) => {
                if !mm.iter().any(|(x, _)| same_value_zero(x, &k)) {
                    mm.push((k, v));
                }
            }
            Target::Set(s) => s.push(k),
            Target::Obj(o) => {
                if matches!(k, Value::Symbol(_)) {
                    continue;
                }
                let pk = js::to_display(&k);
                if !o.contains_key(&pk) {
                    o.insert(pk, v);
                }
            }
        }
    }
    Ok(())
}

/// node.toJSON() without a context (catalog definitions, String(collection) in key outlines).
pub fn to_json_no_ctx(node: &Node) -> Value {
    match &node.kind {
        Kind::Scalar(s) => sval_to_value(&s.value),
        Kind::Alias(src) => {
            let mut o = Object::new();
            o.insert("source".into(), Value::String(src.clone()));
            Value::Object(o)
        }
        Kind::Map { items, class, .. } => {
            let mut set = Vec::new();
            let mut o = Object::new();
            for p in items {
                let k = p.key.as_ref().map_or(Value::Null, to_json_no_ctx);
                if *class == MapClass::Set {
                    set.push(k);
                    continue;
                }
                let sk = match &k {
                    Value::Null => String::new(),
                    Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Symbol(_) => {
                        js::to_display(&k)
                    }
                    other => other.try_to_json().unwrap_or_default(),
                };
                o.insert(sk, p.value.as_ref().map_or(Value::Null, to_json_no_ctx));
            }
            if *class == MapClass::Set {
                Value::Set(set)
            } else {
                Value::Object(o)
            }
        }
        Kind::Seq { items, .. } => Value::Array(
            items
                .iter()
                .map(|it| match it {
                    Item::Node(n) => to_json_no_ctx(n),
                    Item::Pair(p) => {
                        let mut o = Object::new();
                        let k = p.key.as_ref().map_or(Value::Null, to_json_no_ctx);
                        let sk = match &k {
                            Value::Null => String::new(),
                            Value::Bool(_)
                            | Value::Number(_)
                            | Value::String(_)
                            | Value::Symbol(_) => js::to_display(&k),
                            other => other.try_to_json().unwrap_or_default(),
                        };
                        o.insert(sk, p.value.as_ref().map_or(Value::Null, to_json_no_ctx));
                        Value::Object(o)
                    }
                })
                .collect(),
        ),
    }
}

/// String(node) for a node that is not a scalar: JSON.stringify(this) of a collection, `*a` of an alias.
pub fn node_to_string_no_ctx(node: &Node) -> String {
    match &node.kind {
        Kind::Alias(src) => format!("*{src}"),
        Kind::Scalar(s) => js::to_display(&sval_to_value(&s.value)),
        _ => to_json_no_ctx(node).try_to_json().unwrap_or_default(),
    }
}

/// String(scalar.value)
pub fn sval_to_string(v: &SVal) -> String {
    js::to_display(&sval_to_value(v))
}
