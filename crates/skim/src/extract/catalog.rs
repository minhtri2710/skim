//! The typed sink catalog of TS/JS calls (src/extract/catalog.ts): which external calls are side effects, from the
//! declaring package and member, and the TS argument form the shared matcher reads.
use indexmap::IndexMap;
use tsrs_ast::{self as ast, Kind, Node, NodeFlags};
use tsrs_core::P;

use super::calls::{CallExtractor, ExternalTarget};
use super::symbols::Ck;
use super::util::{
    children, decl_name, expression, initializer, skip_cast, text_of, ts5_is_expression,
};
use crate::lang::args::Arg;
use crate::lang::catalog::http_match;
use crate::lang::sql::{SinkMatch, classify_sql};
use skim_core::js;

const MAX_TARGET: usize = 120;

pub struct SinkContext<'x, 'a, 'p> {
    pub call: P<Node>,
    pub ext: &'x ExternalTarget,
    pub ck: Ck<'x>,
    pub extractor: &'x CallExtractor<'a, 'p>,
}

fn getn(n: P<Node>) -> String {
    text_of(ast::get_source_file_of_node(n).expect("node in a file"), n)
}

/// The arguments of a call or new expression (none for "new X" without parentheses).
pub fn call_args(call: P<Node>) -> Vec<P<Node>> {
    call.arguments().iter().map(|a| skip_cast(*a)).collect()
}

/// A const variable's initializer an identifier names.
fn const_initializer(id: P<Node>, ck: Ck) -> Option<P<Node>> {
    let decl = ck
        .c()
        .get_symbol_at_location_exported(id)?
        .value_declaration()?;
    if decl.kind() != Kind::VariableDeclaration
        || !ast::get_combined_node_flags(decl).intersects(NodeFlags::Const)
    {
        return None;
    }
    initializer(decl)
}

fn is_plus(e: P<Node>) -> bool {
    e.kind() == Kind::BinaryExpression
        && e.as_binary_expression().operator_token.kind() == Kind::PlusToken
}

/// Static string value of an expression: literals, templates (with ${expr} placeholders), consts, and +
/// concatenation.
pub fn static_text(expr: Option<P<Node>>, ck: Ck, depth: u32) -> Option<String> {
    let e = skip_cast(expr?);
    if depth > 4 {
        return None;
    }
    match e.kind() {
        Kind::StringLiteral | Kind::NoSubstitutionTemplateLiteral => Some(e.text().to_string()),
        Kind::ParenthesizedExpression | Kind::AsExpression | Kind::SatisfiesExpression => {
            static_text(expression(e), ck, depth + 1)
        }
        Kind::TemplateExpression => {
            let t = e.as_template_expression();
            let mut out = t.head.text().to_string();
            for &span in t.template_spans.nodes() {
                let s = span.as_template_span();
                let x = skip_cast(s.expression);
                match static_text(Some(x), ck, depth + 1) {
                    Some(v) => out.push_str(&v),
                    None => out.push_str(&format!("${{{}}}", getn(x))),
                }
                out.push_str(s.literal.text());
            }
            Some(out)
        }
        Kind::BinaryExpression if is_plus(e) => {
            let b = e.as_binary_expression();
            let left = static_text(Some(b.left), ck, depth + 1);
            let right = static_text(Some(b.right.get()), ck, depth + 1);
            Some(left? + &right?)
        }
        Kind::Identifier => static_text(Some(const_initializer(e, ck)?), ck, depth + 1),
        _ => None,
    }
}

/// Pieces a then b, the last piece of a joined with the first of b.
fn concat(a: Vec<String>, b: Vec<String>) -> Vec<String> {
    let mut out = a;
    let last = out.pop().unwrap_or_default();
    let mut rest = b.into_iter();
    out.push(last + &rest.next().unwrap_or_default());
    out.extend(rest);
    out
}

fn hole() -> Vec<String> {
    vec![String::new(), String::new()]
}

/// Static parts of a string expression, with a run-time value between each two (see Arg::pieces): template
/// placeholders and concatenated values that are not static, consts followed; None when no literal is part of it.
fn ts_pieces(expr: Option<P<Node>>, ck: Ck, depth: u32) -> Option<Vec<String>> {
    let e = skip_cast(expr?);
    if depth > 4 {
        return None;
    }
    match e.kind() {
        Kind::StringLiteral | Kind::NoSubstitutionTemplateLiteral => {
            Some(vec![e.text().to_string()])
        }
        Kind::ParenthesizedExpression | Kind::AsExpression | Kind::SatisfiesExpression => {
            ts_pieces(expression(e), ck, depth + 1)
        }
        Kind::TemplateExpression => {
            let t = e.as_template_expression();
            let mut out = vec![t.head.text().to_string()];
            for &span in t.template_spans.nodes() {
                let s = span.as_template_span();
                out = concat(
                    concat(
                        out,
                        ts_pieces(Some(s.expression), ck, depth + 1).unwrap_or_else(hole),
                    ),
                    vec![s.literal.text().to_string()],
                );
            }
            Some(out)
        }
        Kind::BinaryExpression if is_plus(e) => {
            let b = e.as_binary_expression();
            let left = ts_pieces(Some(b.left), ck, depth + 1);
            let right = ts_pieces(Some(b.right.get()), ck, depth + 1);
            if left.is_none() && right.is_none() {
                return None;
            }
            Some(concat(
                left.unwrap_or_else(hole),
                right.unwrap_or_else(hole),
            ))
        }
        Kind::Identifier => ts_pieces(Some(const_initializer(e, ck)?), ck, depth + 1),
        _ => None,
    }
}

/// A TypeScript argument in the language-neutral form the shared catalog matcher reads.
pub fn ts_arg(expr: P<Node>, ck: Ck) -> Arg {
    let expr = skip_cast(expr);
    let mut strings = Vec::new();
    let mut keys: IndexMap<String, String> = IndexMap::new();
    fn walk(n: P<Node>, ck: Ck, strings: &mut Vec<String>, keys: &mut IndexMap<String, String>) {
        if ts5_is_expression(n)
            && let Some(s) = static_text(Some(n), ck, 0)
        {
            strings.push(s);
            return;
        }
        if n.kind() == Kind::PropertyAssignment
            && let Some(name) =
                decl_name(n).filter(|m| matches!(m.kind(), Kind::Identifier | Kind::StringLiteral))
        {
            keys.entry(name.text().to_string()).or_insert_with(|| {
                let init = initializer(n).expect("property initializer");
                static_text(Some(init), ck, 0).unwrap_or_else(|| getn(init))
            });
        }
        for c in children(n) {
            walk(c, ck, strings, keys);
        }
    }
    walk(expr, ck, &mut strings, &mut keys);
    let reference = match expr.kind() {
        Kind::Identifier => Some((None, expr.text().to_string())),
        Kind::PropertyAccessExpression => {
            let pa = expr.as_property_access_expression();
            Some((
                Some(getn(skip_cast(pa.expression))),
                pa.name.text().to_string(),
            ))
        }
        _ => None,
    };
    Arg {
        name: None,
        text: js::collapse_ws(&getn(expr)),
        str: static_text(Some(expr), ck, 0),
        strings,
        pieces: ts_pieces(Some(expr), ck, 0),
        keys,
        reference,
    }
}

fn describe(expr: Option<P<Node>>, ck: Ck) -> String {
    let Some(e) = expr else { return "?".into() };
    let text = static_text(Some(e), ck, 0).unwrap_or_else(|| getn(skip_cast(e)));
    let flat = js::collapse_ws(&text);
    if js::utf16_len(&flat) > MAX_TARGET {
        format!("{}...", js::slice_utf16(&flat, 0, MAX_TARGET))
    } else {
        flat
    }
}

/// The value of a property of an object literal: its initializer, or the name of a shorthand property.
pub fn property(obj: Option<P<Node>>, name: &str) -> Option<P<Node>> {
    let obj = skip_cast(obj?);
    if obj.kind() != Kind::ObjectLiteralExpression {
        return None;
    }
    for &p in obj.properties() {
        match p.kind() {
            Kind::PropertyAssignment => {
                let n = decl_name(p)?;
                if matches!(n.kind(), Kind::Identifier | Kind::StringLiteral) && n.text() == name {
                    return initializer(p);
                }
            }
            Kind::ShorthandPropertyAssignment => {
                let n = decl_name(p)?;
                if n.text() == name {
                    return Some(n);
                }
            }
            _ => {}
        }
    }
    None
}

fn has_true_property(obj: Option<P<Node>>, name: &str) -> bool {
    property(obj, name).is_some_and(|v| v.kind() == Kind::TrueKeyword)
}

impl SinkContext<'_, '_, '_> {
    fn args(&self) -> Vec<P<Node>> {
        call_args(self.call)
    }

    fn arg(&self, i: usize) -> Option<P<Node>> {
        self.args().get(i).copied()
    }

    fn describe(&self, e: Option<P<Node>>) -> String {
        describe(e, self.ck)
    }

    /// Receiver of a method call: "prisma.order" for prisma.order.create(...).
    fn receiver(&self) -> Option<P<Node>> {
        let callee = expression(self.call)?;
        matches!(
            callee.kind(),
            Kind::PropertyAccessExpression | Kind::ElementAccessExpression
        )
        .then(|| expression(callee))
        .flatten()
    }

    fn receiver_text(&self) -> String {
        self.describe(self.receiver())
    }

    /// Last property name of the receiver: "order" for prisma.order.create(...).
    fn receiver_member(&self) -> String {
        match self.receiver() {
            Some(r) if r.kind() == Kind::PropertyAccessExpression => {
                r.as_property_access_expression().name.text().to_string()
            }
            _ => self.receiver_text(),
        }
    }
}

fn one(kind: &str, operation: &str, idempotent: bool, target: String) -> Option<Vec<SinkMatch>> {
    Some(vec![SinkMatch {
        kind: kind.into(),
        operation: operation.into(),
        idempotent,
        target,
        confidence: 1.0,
        columns: vec![],
    }])
}

// ---------------------------------------------------------------- SQL

fn sql_arg(ctx: &SinkContext) -> Option<Vec<SinkMatch>> {
    let arg = ctx.arg(0);
    // a query config object ({ text, values }) carries the statement in text or sql
    let pieces = ts_pieces(arg, ctx.ck, 0).or_else(|| {
        ts_pieces(
            property(arg, "text").or_else(|| property(arg, "sql")),
            ctx.ck,
            0,
        )
    });
    Some(classify_sql(pieces.as_deref()))
}

// ---------------------------------------------------------------- method tables

#[derive(Clone, Copy)]
struct Op {
    kind: &'static str,
    operation: &'static str,
    idempotent: bool,
}

const fn write(operation: &'static str, idempotent: bool) -> Op {
    Op {
        kind: "db-write",
        operation,
        idempotent,
    }
}

const fn read(operation: &'static str) -> Op {
    Op {
        kind: "db-read",
        operation,
        idempotent: true,
    }
}

type Table = &'static [(&'static str, Op)];

fn lookup(ops: Table, member: &str) -> Option<Op> {
    ops.iter()
        .find_map(|(names, op)| names.split(' ').any(|n| n == member).then_some(*op))
}

fn table(
    ctx: &SinkContext,
    ops: Table,
    target: fn(&SinkContext) -> String,
    upsert_when: Option<fn(&SinkContext) -> bool>,
) -> Option<Vec<SinkMatch>> {
    let op = lookup(ops, &ctx.ext.member)?;
    let upsert = op.kind == "db-write" && !op.idempotent && upsert_when.is_some_and(|f| f(ctx));
    one(
        op.kind,
        if upsert { "upsert" } else { op.operation },
        upsert || op.idempotent,
        target(ctx),
    )
}

const PRISMA_OPS: Table = &[
    (
        "create createMany createManyAndReturn",
        write("insert", false),
    ),
    (
        "update updateMany updateManyAndReturn",
        write("update", false),
    ),
    ("upsert", write("upsert", true)),
    ("delete deleteMany", write("delete", true)),
    (
        "findUnique findUniqueOrThrow findFirst findFirstOrThrow findMany count aggregate groupBy",
        read("select"),
    ),
];

const MONGOOSE_OPS: Table = &[
    ("create insertMany insertOne", write("insert", false)),
    ("save", write("save", false)),
    ("bulkWrite", write("write", false)),
    (
        "updateOne updateMany findOneAndUpdate findByIdAndUpdate replaceOne findOneAndReplace",
        write("update", false),
    ),
    (
        "deleteOne deleteMany findOneAndDelete findByIdAndDelete",
        write("delete", true),
    ),
    (
        "find findOne findById countDocuments estimatedDocumentCount exists aggregate distinct",
        read("select"),
    ),
];

const TYPEORM_OPS: Table = &[
    ("save", write("save", false)),
    ("insert", write("insert", false)),
    ("update increment decrement", write("update", false)),
    ("upsert", write("upsert", true)),
    ("delete remove softDelete softRemove", write("delete", true)),
    (
        "find findBy findOne findOneBy findOneOrFail findOneByOrFail findAndCount findAndCountBy count countBy exist exists existsBy",
        read("select"),
    ),
];

const CHAIN_OPS: Table = &[
    ("insert", write("insert", false)),
    ("update increment decrement", write("update", false)),
    ("del delete truncate", write("delete", true)),
    ("upsert", write("upsert", true)),
    ("select first pluck", read("select")),
];
const CHAIN_UPSERT: &[&str] = &[
    "onConflict",
    "merge",
    "ignore",
    "onConflictDoNothing",
    "onConflictDoUpdate",
    "onDuplicateKeyUpdate",
];
const CHAIN_TABLE: &[&str] = &["into", "from", "table"];
const TABLE_ARG_MEMBERS: &[&str] = &["insert", "update", "upsert", "delete"];

/// Calls of a fluent chain, outermost first: knex("t").insert(x).onConflict("id").merge().
fn chain_calls(call: P<Node>) -> Vec<P<Node>> {
    let mut top = call;
    while let Some(p) =
        super::util::parent(top).filter(|p| p.kind() == Kind::PropertyAccessExpression)
        && let Some(pp) = super::util::parent(p)
            .filter(|pp| pp.kind() == Kind::CallExpression && expression(*pp) == Some(p))
    {
        top = pp;
    }
    let mut out = Vec::new();
    let mut cur = Some(top);
    while let Some(c) = cur.filter(|c| c.kind() == Kind::CallExpression) {
        out.push(c);
        let callee = expression(c);
        cur = match callee {
            Some(e) if e.kind() == Kind::PropertyAccessExpression => expression(e),
            e => e,
        };
    }
    out
}

fn chain_name(call: P<Node>) -> Option<&'static str> {
    expression(call)
        .filter(|e| e.kind() == Kind::PropertyAccessExpression)
        .map(|e| e.as_property_access_expression().name.text())
}

/// Table of a fluent query: drizzle db.insert(orders), or knex("orders") / .into("orders") / .from("orders") in the
/// chain.
fn chain_target(ctx: &SinkContext) -> String {
    let own = ctx.arg(0);
    let is_table_ref =
        own.is_some_and(|o| matches!(o.kind(), Kind::Identifier | Kind::PropertyAccessExpression));
    if TABLE_ARG_MEMBERS.contains(&ctx.ext.member.as_str())
        && is_table_ref
        && static_text(own, ctx.ck, 0).is_none()
    {
        return ctx.describe(own);
    }
    for c in chain_calls(ctx.call) {
        let Some(first) = call_args(c).first().copied() else {
            continue;
        };
        match chain_name(c) {
            Some(n) if !CHAIN_TABLE.contains(&n) => {}
            _ => return ctx.describe(Some(first)),
        }
    }
    "?".into()
}

fn chain_upsert(ctx: &SinkContext) -> bool {
    chain_calls(ctx.call)
        .into_iter()
        .any(|c| chain_name(c).is_some_and(|n| CHAIN_UPSERT.contains(&n)))
}

fn mongoose_upsert(ctx: &SinkContext) -> bool {
    ctx.args()
        .into_iter()
        .any(|a| has_true_property(Some(a), "upsert"))
}

const REDIS_OPS: Table = &[
    (
        "set setex psetex mset hset hmset del unlink expire pexpire expireat hdel srem zrem sadd zadd setnx hsetnx persist",
        Op {
            kind: "db-write",
            operation: "set",
            idempotent: true,
        },
    ),
    (
        "incr incrby incrbyfloat decr decrby hincrby hincrbyfloat lpush rpush lpop rpop xadd append getset",
        Op {
            kind: "db-write",
            operation: "mutate",
            idempotent: false,
        },
    ),
    (
        "get mget hget hgetall hmget exists smembers sismember zrange zscore lrange scan keys ttl pttl",
        read("get"),
    ),
];

fn redis(ctx: &SinkContext) -> Option<Vec<SinkMatch>> {
    let member = js::to_lower(&ctx.ext.member);
    if member == "publish" {
        return one("queue-publish", "publish", false, ctx.describe(ctx.arg(0)));
    }
    let op = lookup(REDIS_OPS, &member)?;
    one(op.kind, &member, op.idempotent, ctx.describe(ctx.arg(0)))
}

// ---------------------------------------------------------------- queues

fn kafka_topics(record: Option<P<Node>>, ctx: &SinkContext) -> String {
    if let Some(topic) = property(record, "topic") {
        return ctx.describe(Some(topic));
    }
    match property(record, "topicMessages") {
        Some(many) => ctx.describe(Some(many)),
        None => "?".into(),
    }
}

fn kafka(ctx: &SinkContext) -> Option<Vec<SinkMatch>> {
    match ctx.ext.member.as_str() {
        "send" | "sendBatch" => one(
            "queue-publish",
            "publish",
            false,
            kafka_topics(ctx.arg(0), ctx),
        ),
        "run" => one("queue-consume", "consume", true, ctx.receiver_text()),
        _ => None,
    }
}

fn amqp(ctx: &SinkContext) -> Option<Vec<SinkMatch>> {
    let (a0, a1) = (ctx.arg(0), ctx.arg(1));
    match ctx.ext.member.as_str() {
        "publish" => one(
            "queue-publish",
            "publish",
            false,
            format!("{}:{}", ctx.describe(a0), ctx.describe(a1)),
        ),
        "sendToQueue" => one("queue-publish", "publish", false, ctx.describe(a0)),
        "consume" => one("queue-consume", "consume", true, ctx.describe(a0)),
        _ => None,
    }
}

/// NestJS ClientProxy: send (request-response) and emit (event) publish to @MessagePattern/@EventPattern consumers.
fn nest_client(ctx: &SinkContext) -> Option<Vec<SinkMatch>> {
    one(
        "queue-publish",
        "publish",
        false,
        format!("nest:{}", ctx.describe(ctx.arg(0))),
    )
}

fn bullmq(ctx: &SinkContext) -> Option<Vec<SinkMatch>> {
    let (a0, a2) = (ctx.arg(0), ctx.arg(2));
    match ctx.ext.member.as_str() {
        "add" => one(
            "queue-publish",
            "publish",
            property(a2, "jobId").is_some(),
            format!("{}:{}", ctx.receiver_text(), ctx.describe(a0)),
        ),
        "addBulk" => one("queue-publish", "publish", false, ctx.receiver_text()),
        "Worker" => one("queue-consume", "consume", true, ctx.describe(a0)),
        _ => None,
    }
}

/// AWS SDK v3: client.send(new XCommand(input)); the command class decides the effect.
fn aws_send(ctx: &SinkContext) -> Option<Vec<SinkMatch>> {
    let cmd = ctx.arg(0).filter(|c| c.kind() == Kind::NewExpression)?;
    let ext = ctx.extractor.external_of(expression(cmd)?, ctx.ck)?;
    let input = call_args(cmd).first().copied();
    let prop = |name: &str| ctx.describe(property(input, name));
    let command = ext.member.as_str();
    match ext.pkg.as_str() {
        "@aws-sdk/client-sqs" => match command {
            "SendMessageCommand" | "SendMessageBatchCommand" => {
                let dedup = property(input, "MessageDeduplicationId").is_some();
                one("queue-publish", "publish", dedup, prop("QueueUrl"))
            }
            "ReceiveMessageCommand" => one("queue-consume", "receive", true, prop("QueueUrl")),
            _ => None,
        },
        "@aws-sdk/client-sns" => match command {
            "PublishCommand" | "PublishBatchCommand" => {
                one("queue-publish", "publish", false, prop("TopicArn"))
            }
            _ => None,
        },
        "@aws-sdk/client-s3" => {
            let target = format!("s3:{}/{}", prop("Bucket"), prop("Key"));
            match command {
                "PutObjectCommand"
                | "CopyObjectCommand"
                | "DeleteObjectCommand"
                | "DeleteObjectsCommand"
                | "CompleteMultipartUploadCommand" => one(
                    "fs-write",
                    if command.starts_with("Delete") {
                        "delete"
                    } else {
                        "put"
                    },
                    true,
                    target,
                ),
                "GetObjectCommand"
                | "HeadObjectCommand"
                | "ListObjectsCommand"
                | "ListObjectsV2Command" => one("fs-read", "get", true, target),
                _ => None,
            }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------- HTTP

fn http(method: Option<&str>, target: String) -> Option<Vec<SinkMatch>> {
    Some(vec![http_match(method, target)])
}

/// Method from an options object: "GET" when absent, None when not static.
fn method_of(options: Option<P<Node>>, ctx: &SinkContext) -> Option<String> {
    let Some(o) = options else {
        return Some("GET".into());
    };
    if o.kind() != Kind::ObjectLiteralExpression {
        return None;
    }
    match property(Some(o), "method") {
        Some(m) => static_text(Some(m), ctx.ck, 0),
        None => Some("GET".into()),
    }
}

fn fetch_like(ctx: &SinkContext) -> Option<Vec<SinkMatch>> {
    let (url, init) = (ctx.arg(0), ctx.arg(1));
    http(method_of(init, ctx).as_deref(), ctx.describe(url))
}

fn axios(ctx: &SinkContext) -> Option<Vec<SinkMatch>> {
    let member = ctx.ext.member.as_str();
    let (a0, a1) = (ctx.arg(0), ctx.arg(1));
    if matches!(
        member,
        "get" | "delete" | "head" | "options" | "post" | "put" | "patch"
    ) {
        return http(Some(member), ctx.describe(a0));
    }
    let axios_class = member
        .strip_prefix("Axios")
        .is_some_and(|r| r.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    if member == "request" || member == "axios" || axios_class {
        if a0.is_some() && static_text(a0, ctx.ck, 0).is_some() {
            return http(method_of(a1, ctx).as_deref(), ctx.describe(a0));
        }
        return http(
            method_of(a0, ctx).as_deref(),
            ctx.describe(property(a0, "url")),
        );
    }
    None
}

fn node_http(ctx: &SinkContext) -> Option<Vec<SinkMatch>> {
    let (a0, a1) = (ctx.arg(0), ctx.arg(1));
    let is_obj = |e: Option<P<Node>>| e.is_some_and(|e| e.kind() == Kind::ObjectLiteralExpression);
    let target = if is_obj(a0) {
        ctx.describe(property(a0, "hostname").or_else(|| property(a0, "host")))
    } else {
        ctx.describe(a0)
    };
    match ctx.ext.member.as_str() {
        "get" => http(Some("GET"), target),
        "request" => {
            let options = if is_obj(a0) {
                a0
            } else if is_obj(a1) {
                a1
            } else {
                None
            };
            http(method_of(options, ctx).as_deref(), target)
        }
        _ => None,
    }
}

// ---------------------------------------------------------------- fs / process

const FS_WRITE: &[&str] = &[
    "writeFile",
    "appendFile",
    "createWriteStream",
    "mkdir",
    "mkdtemp",
    "rm",
    "rmdir",
    "unlink",
    "rename",
    "copyFile",
    "cp",
    "truncate",
    "write",
    "writev",
    "symlink",
    "link",
    "chmod",
    "chown",
    "utimes",
];
const FS_READ: &[&str] = &[
    "readFile",
    "readdir",
    "createReadStream",
    "stat",
    "lstat",
    "exists",
    "access",
    "realpath",
    "readlink",
    "open",
    "opendir",
    "read",
    "readv",
];
const FS_NON_IDEMPOTENT: &[&str] = &[
    "appendFile",
    "write",
    "writev",
    "createWriteStream",
    "mkdtemp",
];

/// The member without a trailing "Sync", as /^(...)(Sync)?$/ sees it.
fn base_of(member: &str, names: &[&str]) -> bool {
    names.contains(&member)
        || member
            .strip_suffix("Sync")
            .is_some_and(|b| names.contains(&b))
}

fn fs(ctx: &SinkContext) -> Option<Vec<SinkMatch>> {
    let member = ctx.ext.member.as_str();
    let target = ctx.describe(ctx.arg(0));
    let operation = member.strip_suffix("Sync").unwrap_or(member);
    if base_of(member, FS_WRITE) {
        return one(
            "fs-write",
            operation,
            !base_of(member, FS_NON_IDEMPOTENT),
            target,
        );
    }
    if base_of(member, FS_READ) {
        return one("fs-read", operation, true, target);
    }
    None
}

fn child_process(ctx: &SinkContext) -> Option<Vec<SinkMatch>> {
    let member = ctx.ext.member.as_str();
    one(
        "process",
        member.strip_suffix("Sync").unwrap_or(member),
        false,
        ctx.describe(ctx.arg(0)),
    )
}

// ---------------------------------------------------------------- catalog

/// /./: a member with a character other than a line terminator.
fn any(m: &str) -> bool {
    m.chars()
        .any(|c| !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
}

struct Entry {
    packages: &'static [&'static str],
    member: fn(&str) -> bool,
    classify: fn(&SinkContext) -> Option<Vec<SinkMatch>>,
}

const PRISMA: &[&str] = &[".prisma", "@prisma/client", "prisma-lite"];

const CATALOG: &[Entry] = &[
    Entry {
        packages: &["pg", "mysql2", "mysql2/promise"],
        member: |m| m == "query" || m == "execute",
        classify: sql_arg,
    },
    Entry {
        packages: PRISMA,
        member: |m| {
            matches!(
                m,
                "$executeRaw" | "$queryRaw" | "$executeRawUnsafe" | "$queryRawUnsafe"
            )
        },
        classify: sql_arg,
    },
    Entry {
        packages: PRISMA,
        member: any,
        classify: |c| table(c, PRISMA_OPS, |c| c.receiver_member(), None),
    },
    Entry {
        packages: &["mongoose"],
        member: any,
        classify: |c| {
            table(
                c,
                MONGOOSE_OPS,
                |c| c.receiver_text(),
                Some(mongoose_upsert),
            )
        },
    },
    Entry {
        packages: &["typeorm"],
        member: |m| m == "query",
        classify: sql_arg,
    },
    Entry {
        packages: &["typeorm"],
        member: any,
        classify: |c| table(c, TYPEORM_OPS, |c| c.receiver_text(), None),
    },
    Entry {
        packages: &["knex", "drizzle-orm"],
        member: |m| m == "raw" || m == "execute",
        classify: sql_arg,
    },
    Entry {
        packages: &["knex", "drizzle-orm"],
        member: any,
        classify: |c| table(c, CHAIN_OPS, chain_target, Some(chain_upsert)),
    },
    Entry {
        packages: &["ioredis", "redis", "@redis/client"],
        member: any,
        classify: redis,
    },
    Entry {
        packages: &["kafkajs", "kafka-lite"],
        member: |m| matches!(m, "send" | "sendBatch" | "run"),
        classify: kafka,
    },
    Entry {
        packages: &["amqplib"],
        member: |m| matches!(m, "publish" | "sendToQueue" | "consume"),
        classify: amqp,
    },
    Entry {
        packages: &["bullmq"],
        member: |m| matches!(m, "add" | "addBulk" | "Worker"),
        classify: bullmq,
    },
    Entry {
        packages: &["@nestjs/microservices"],
        member: |m| m == "send" || m == "emit",
        classify: nest_client,
    },
    Entry {
        packages: &[
            "@smithy/smithy-client",
            "@aws-sdk/smithy-client",
            "@aws-sdk/client-sqs",
            "@aws-sdk/client-sns",
            "@aws-sdk/client-s3",
        ],
        member: |m| m == "send",
        classify: aws_send,
    },
    Entry {
        packages: &["axios"],
        member: any,
        classify: axios,
    },
    Entry {
        packages: &[
            "global",
            "node",
            "bun-types",
            "undici-types",
            "node-fetch",
            "undici",
        ],
        member: |m| m == "fetch",
        classify: fetch_like,
    },
    Entry {
        packages: &["undici"],
        member: |m| m == "request",
        classify: fetch_like,
    },
    Entry {
        packages: &["node:http", "node:https"],
        member: |m| m == "request" || m == "get",
        classify: node_http,
    },
    Entry {
        packages: &["node:fs", "node:fs/promises"],
        member: any,
        classify: fs,
    },
    Entry {
        packages: &["node:child_process"],
        member: |m| base_of(m, &["exec", "execFile", "spawn", "fork"]),
        classify: child_process,
    },
];

/// Effects of a call by the first catalog entry for its package and member that classifies it (several for a SQL
/// text of several statements), or None for calls without side effects.
pub fn classify_call(ctx: &SinkContext) -> Option<Vec<SinkMatch>> {
    CATALOG
        .iter()
        .filter(|e| e.packages.contains(&ctx.ext.pkg.as_str()) && (e.member)(&ctx.ext.member))
        .find_map(|e| (e.classify)(ctx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::program::Project;
    use crate::extract::symbols::Checkers;
    use crate::tmpdir::TmpDir;
    use crate::workspace::load_workspace;

    #[test]
    fn argument_keys_keep_first_explicit_values() {
        let root = TmpDir::new("catalog-keys");
        std::fs::write(
            root.join("args.ts"),
            "f({constructor: 'first', nested: {constructor: 'later', 'toString': 'text'}});",
        )
        .unwrap();
        let ws = load_workspace(root.str()).unwrap();
        let project = Project::load(&ws.projects[0], &["args.ts".into()]).unwrap();
        let cx = Checkers::new(&project);
        let sf = project.source_file("args.ts").unwrap();
        let call = expression(sf.as_node().statements()[0]).unwrap();
        let keys = ts_arg(call_args(call)[0], cx.of("args.ts").unwrap()).keys;
        assert_eq!(keys["constructor"], "first");
        assert_eq!(keys["toString"], "text");
        assert!(!keys.contains_key("valueOf"));
    }
}
