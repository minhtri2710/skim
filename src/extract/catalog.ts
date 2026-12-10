import ts from "typescript";
import type { EffectKind } from "../model.ts";
import type { Arg } from "../lang/args.ts";
import type { ExternalTarget } from "./calls.ts";

/** How one external call is classified as a side effect. */
export interface SinkMatch {
  kind: EffectKind;
  /** insert | update | upsert | delete | select | publish | consume | get | post | ... */
  operation: string;
  /** Safe to repeat: upsert, ON CONFLICT, INSERT IGNORE, deletes, reads, idempotent HTTP methods. */
  idempotent: boolean;
  /** Table, model, topic, URL, path or key the effect touches; "?" when unknown. */
  target: string;
  /** 1 when the operation is known statically, lower when it depends on dynamic values. */
  confidence: number;
}

interface SinkContext {
  call: ts.CallExpression | ts.NewExpression;
  ext: ExternalTarget;
  checker: ts.TypeChecker;
  /** External declaration an expression refers to, e.g. the class of "new SendMessageCommand(...)". */
  externalOf(expr: ts.Expression): ExternalTarget | undefined;
}

type Classifier = (ctx: SinkContext) => SinkMatch | null;

interface CatalogEntry {
  /** Package names as derived from declaration paths (see packageOfDeclaration). */
  packages: readonly string[];
  /** Matched against the declared member name (ExternalTarget.member). */
  member: RegExp;
  classify: Classifier;
}

const MAX_TARGET = 120;

function args(ctx: SinkContext): readonly ts.Expression[] {
  return ctx.call.arguments ?? [];
}

/** Static string value of an expression: literals, templates (with ${expr} placeholders), consts, and + concatenation. */
export function staticText(expr: ts.Expression | undefined, checker: ts.TypeChecker, depth = 0): string | undefined {
  if (!expr || depth > 4) return undefined;
  if (ts.isStringLiteralLike(expr)) return expr.text;
  if (ts.isParenthesizedExpression(expr) || ts.isAsExpression(expr) || ts.isSatisfiesExpression(expr)) {
    return staticText(expr.expression, checker, depth + 1);
  }
  if (ts.isTemplateExpression(expr)) {
    let out = expr.head.text;
    for (const span of expr.templateSpans) {
      out += staticText(span.expression, checker, depth + 1) ?? `\${${span.expression.getText()}}`;
      out += span.literal.text;
    }
    return out;
  }
  if (ts.isBinaryExpression(expr) && expr.operatorToken.kind === ts.SyntaxKind.PlusToken) {
    const left = staticText(expr.left, checker, depth + 1);
    const right = staticText(expr.right, checker, depth + 1);
    return left !== undefined && right !== undefined ? left + right : undefined;
  }
  if (ts.isIdentifier(expr)) {
    const decl = checker.getSymbolAtLocation(expr)?.valueDeclaration;
    if (decl && ts.isVariableDeclaration(decl) && decl.initializer && ts.getCombinedNodeFlags(decl) & ts.NodeFlags.Const) {
      return staticText(decl.initializer, checker, depth + 1);
    }
  }
  return undefined;
}

/** A TypeScript argument in the language-neutral form the shared catalog matcher reads. */
export function tsArg(expr: ts.Expression, checker: ts.TypeChecker): Arg {
  const strings: string[] = [];
  const keys: Record<string, string> = {};
  const walk = (n: ts.Node): void => {
    if (ts.isExpression(n)) {
      const s = staticText(n, checker);
      if (s !== undefined) {
        strings.push(s);
        return;
      }
    }
    if (ts.isPropertyAssignment(n) && (ts.isIdentifier(n.name) || ts.isStringLiteral(n.name)) && !(n.name.text in keys)) {
      keys[n.name.text] = staticText(n.initializer, checker) ?? n.initializer.getText();
    }
    ts.forEachChild(n, walk);
  };
  walk(expr);
  const isRef = ts.isIdentifier(expr) || ts.isPropertyAccessExpression(expr);
  return {
    name: null,
    text: expr.getText().replace(/\s+/g, " ").trim(),
    str: staticText(expr, checker) ?? null,
    strings,
    keys,
    ref: !isRef ? null : ts.isIdentifier(expr) ? { receiver: null, name: expr.text } : { receiver: expr.expression.getText(), name: expr.name.text },
  };
}

function describe(expr: ts.Expression | undefined, checker: ts.TypeChecker): string {
  if (!expr) return "?";
  const text = staticText(expr, checker) ?? expr.getText();
  const flat = text.replace(/\s+/g, " ").trim();
  return flat.length > MAX_TARGET ? `${flat.slice(0, MAX_TARGET)}...` : flat;
}

function property(obj: ts.Expression | undefined, name: string): ts.Expression | undefined {
  if (!obj || !ts.isObjectLiteralExpression(obj)) return undefined;
  for (const p of obj.properties) {
    if (ts.isPropertyAssignment(p) && (ts.isIdentifier(p.name) || ts.isStringLiteral(p.name)) && p.name.text === name) return p.initializer;
    if (ts.isShorthandPropertyAssignment(p) && p.name.text === name) return p.name;
  }
  return undefined;
}

function hasTrueProperty(obj: ts.Expression | undefined, name: string): boolean {
  return property(obj, name)?.kind === ts.SyntaxKind.TrueKeyword;
}

/** Receiver of a method call: "prisma.order" for prisma.order.create(...). */
function receiver(ctx: SinkContext): ts.Expression | undefined {
  const callee = ctx.call.expression;
  return ts.isPropertyAccessExpression(callee) || ts.isElementAccessExpression(callee) ? callee.expression : undefined;
}

function receiverText(ctx: SinkContext): string {
  return describe(receiver(ctx), ctx.checker);
}

/** Last property name of the receiver: "order" for prisma.order.create(...). */
function receiverMember(ctx: SinkContext): string {
  const r = receiver(ctx);
  if (r && ts.isPropertyAccessExpression(r)) return r.name.text;
  return receiverText(ctx);
}

// ---------------------------------------------------------------- SQL

const SQL_COMMENT = /--[^\n]*|\/\*[\s\S]*?\*\//g;

export function classifySql(sql: string): Omit<SinkMatch, "confidence"> {
  const text = sql.replace(SQL_COMMENT, " ").replace(/\s+/g, " ").trim();
  const upper = text.toUpperCase();
  let verb = /^\(*\s*([A-Z]+)/.exec(upper)?.[1] ?? "";
  if (verb === "WITH") verb = /\b(INSERT|UPDATE|DELETE|MERGE)\b/.exec(upper)?.[1] ?? "SELECT";
  const table = (re: RegExp) => re.exec(text)?.[1]?.replace(/["`]/g, "") ?? "?";
  const ident = "([\\w.\"`]+)";
  switch (verb) {
    case "SELECT":
      return { kind: "db-read", operation: "select", idempotent: true, target: table(new RegExp(`\\bFROM\\s+${ident}`, "i")) };
    case "INSERT": {
      const target = table(new RegExp(`\\bINTO\\s+${ident}`, "i"));
      const upsert = /\bON\s+CONFLICT\b|\bON\s+DUPLICATE\s+KEY\s+UPDATE\b|^INSERT\s+(OR\s+(IGNORE|REPLACE)\s+|IGNORE\b)/.test(upper);
      return upsert
        ? { kind: "db-write", operation: "upsert", idempotent: true, target }
        : { kind: "db-write", operation: "insert", idempotent: false, target };
    }
    case "REPLACE":
      return { kind: "db-write", operation: "upsert", idempotent: true, target: table(new RegExp(`\\bINTO\\s+${ident}`, "i")) };
    case "MERGE":
      return { kind: "db-write", operation: "upsert", idempotent: true, target: table(new RegExp(`\\bINTO\\s+${ident}`, "i")) };
    case "UPDATE":
      return { kind: "db-write", operation: "update", idempotent: false, target: table(new RegExp(`^UPDATE\\s+${ident}`, "i")) };
    case "DELETE":
      return { kind: "db-write", operation: "delete", idempotent: true, target: table(new RegExp(`\\bFROM\\s+${ident}`, "i")) };
    case "CREATE":
    case "ALTER":
    case "DROP":
    case "TRUNCATE":
      return { kind: "db-write", operation: "ddl", idempotent: false, target: "?" };
    default:
      return { kind: "db-write", operation: "query", idempotent: false, target: "?" };
  }
}

function sqlArg(index: number): Classifier {
  return (ctx) => {
    const arg = args(ctx)[index];
    const sql = staticText(arg, ctx.checker) ?? staticText(property(arg, "text") ?? property(arg, "sql"), ctx.checker);
    if (sql === undefined) return { kind: "db-write", operation: "query", idempotent: false, target: "?", confidence: 0.5 };
    const match = classifySql(sql);
    return { ...match, confidence: match.operation === "query" ? 0.5 : 1 };
  };
}

// ---------------------------------------------------------------- method tables

interface Op {
  kind: EffectKind;
  operation: string;
  idempotent: boolean;
}

const write = (operation: string, idempotent: boolean): Op => ({ kind: "db-write", operation, idempotent });
const read = (operation = "select"): Op => ({ kind: "db-read", operation, idempotent: true });

function table(ops: Record<string, Op>, target: (ctx: SinkContext) => string, upsertWhen?: (ctx: SinkContext) => boolean): Classifier {
  return (ctx) => {
    const op = ops[ctx.ext.member];
    if (!op) return null;
    const upsert = op.kind === "db-write" && !op.idempotent && upsertWhen?.(ctx) === true;
    return {
      kind: op.kind,
      operation: upsert ? "upsert" : op.operation,
      idempotent: upsert || op.idempotent,
      target: target(ctx),
      confidence: 1,
    };
  };
}

function names(list: string, op: Op): Record<string, Op> {
  return Object.fromEntries(list.split(" ").map((n) => [n, op]));
}

const PRISMA_OPS: Record<string, Op> = {
  ...names("create createMany createManyAndReturn", write("insert", false)),
  ...names("update updateMany updateManyAndReturn", write("update", false)),
  ...names("upsert", write("upsert", true)),
  ...names("delete deleteMany", write("delete", true)),
  ...names("findUnique findUniqueOrThrow findFirst findFirstOrThrow findMany count aggregate groupBy", read()),
};

const MONGOOSE_OPS: Record<string, Op> = {
  ...names("create insertMany insertOne", write("insert", false)),
  ...names("save", write("save", false)),
  ...names("bulkWrite", write("write", false)),
  ...names("updateOne updateMany findOneAndUpdate findByIdAndUpdate replaceOne findOneAndReplace", write("update", false)),
  ...names("deleteOne deleteMany findOneAndDelete findByIdAndDelete", write("delete", true)),
  ...names("find findOne findById countDocuments estimatedDocumentCount exists aggregate distinct", read()),
};

const TYPEORM_OPS: Record<string, Op> = {
  ...names("save", write("save", false)),
  ...names("insert", write("insert", false)),
  ...names("update increment decrement", write("update", false)),
  ...names("upsert", write("upsert", true)),
  ...names("delete remove softDelete softRemove", write("delete", true)),
  ...names("find findBy findOne findOneBy findOneOrFail findOneByOrFail findAndCount findAndCountBy count countBy exist exists existsBy", read()),
};

const CHAIN_OPS: Record<string, Op> = {
  ...names("insert", write("insert", false)),
  ...names("update increment decrement", write("update", false)),
  ...names("del delete truncate", write("delete", true)),
  ...names("upsert", write("upsert", true)),
  ...names("select first pluck", read()),
};
const CHAIN_UPSERT = new Set(["onConflict", "merge", "ignore", "onConflictDoNothing", "onConflictDoUpdate", "onDuplicateKeyUpdate"]);
const CHAIN_TABLE = new Set(["into", "from", "table"]);

/** Calls of a fluent chain, outermost first: knex("t").insert(x).onConflict("id").merge(). */
function chainCalls(call: ts.CallExpression | ts.NewExpression): ts.CallExpression[] {
  let top: ts.Node = call;
  while (ts.isPropertyAccessExpression(top.parent) && ts.isCallExpression(top.parent.parent) && top.parent.parent.expression === top.parent) {
    top = top.parent.parent;
  }
  const out: ts.CallExpression[] = [];
  let cur: ts.Expression = top as ts.Expression;
  while (ts.isCallExpression(cur)) {
    out.push(cur);
    cur = ts.isPropertyAccessExpression(cur.expression) ? cur.expression.expression : cur.expression;
  }
  return out;
}

function chainName(call: ts.CallExpression): string | undefined {
  return ts.isPropertyAccessExpression(call.expression) ? call.expression.name.text : undefined;
}

const TABLE_ARG_MEMBERS = new Set(["insert", "update", "upsert", "delete"]);

/** Table of a fluent query: drizzle db.insert(orders), or knex("orders") / .into("orders") / .from("orders") in the chain. */
function chainTarget(ctx: SinkContext): string {
  const own = args(ctx)[0];
  const isTableRef = own !== undefined && (ts.isIdentifier(own) || ts.isPropertyAccessExpression(own));
  if (TABLE_ARG_MEMBERS.has(ctx.ext.member) && isTableRef && staticText(own, ctx.checker) === undefined) {
    return describe(own, ctx.checker);
  }
  for (const c of chainCalls(ctx.call)) {
    const name = chainName(c);
    const first = c.arguments[0];
    if (!first) continue;
    if ((name !== undefined && CHAIN_TABLE.has(name)) || name === undefined) {
      return describe(first, ctx.checker);
    }
  }
  return "?";
}

function chainUpsert(ctx: SinkContext): boolean {
  return chainCalls(ctx.call).some((c) => {
    const name = chainName(c);
    return name !== undefined && CHAIN_UPSERT.has(name);
  });
}

const MONGOOSE_UPSERT = (ctx: SinkContext): boolean => args(ctx).some((a) => hasTrueProperty(a, "upsert"));

const REDIS_OPS: Record<string, Op> = {
  ...names("set setex psetex mset hset hmset del unlink expire pexpire expireat hdel srem zrem sadd zadd setnx hsetnx persist", {
    kind: "db-write",
    operation: "set",
    idempotent: true,
  }),
  ...names("incr incrby incrbyfloat decr decrby hincrby hincrbyfloat lpush rpush lpop rpop xadd append getset", {
    kind: "db-write",
    operation: "mutate",
    idempotent: false,
  }),
  ...names("get mget hget hgetall hmget exists smembers sismember zrange zscore lrange scan keys ttl pttl", read("get")),
};

function redis(ctx: SinkContext): SinkMatch | null {
  const member = ctx.ext.member.toLowerCase();
  if (member === "publish") {
    return { kind: "queue-publish", operation: "publish", idempotent: false, target: describe(args(ctx)[0], ctx.checker), confidence: 1 };
  }
  const op = REDIS_OPS[member];
  if (!op) return null;
  return { kind: op.kind, operation: member, idempotent: op.idempotent, target: describe(args(ctx)[0], ctx.checker), confidence: 1 };
}

// ---------------------------------------------------------------- queues

function kafkaTopics(record: ts.Expression | undefined, ctx: SinkContext): string {
  const topic = property(record, "topic");
  if (topic) return describe(topic, ctx.checker);
  const many = property(record, "topicMessages");
  return many ? describe(many, ctx.checker) : "?";
}

function kafka(ctx: SinkContext): SinkMatch | null {
  switch (ctx.ext.member) {
    case "send":
      return { kind: "queue-publish", operation: "publish", idempotent: false, target: kafkaTopics(args(ctx)[0], ctx), confidence: 1 };
    case "sendBatch":
      return { kind: "queue-publish", operation: "publish", idempotent: false, target: kafkaTopics(args(ctx)[0], ctx), confidence: 1 };
    case "run":
      return { kind: "queue-consume", operation: "consume", idempotent: true, target: receiverText(ctx), confidence: 1 };
    default:
      return null;
  }
}

function amqp(ctx: SinkContext): SinkMatch | null {
  const [a0, a1] = args(ctx);
  switch (ctx.ext.member) {
    case "publish":
      return { kind: "queue-publish", operation: "publish", idempotent: false, target: `${describe(a0, ctx.checker)}:${describe(a1, ctx.checker)}`, confidence: 1 };
    case "sendToQueue":
      return { kind: "queue-publish", operation: "publish", idempotent: false, target: describe(a0, ctx.checker), confidence: 1 };
    case "consume":
      return { kind: "queue-consume", operation: "consume", idempotent: true, target: describe(a0, ctx.checker), confidence: 1 };
    default:
      return null;
  }
}

/** NestJS ClientProxy: send (request-response) and emit (event) publish to @MessagePattern/@EventPattern consumers. */
function nestClient(ctx: SinkContext): SinkMatch {
  return { kind: "queue-publish", operation: "publish", idempotent: false, target: `nest:${describe(args(ctx)[0], ctx.checker)}`, confidence: 1 };
}

function bullmq(ctx: SinkContext): SinkMatch | null {
  const [a0, , a2] = args(ctx);
  switch (ctx.ext.member) {
    case "add":
      return {
        kind: "queue-publish",
        operation: "publish",
        idempotent: property(a2, "jobId") !== undefined,
        target: `${receiverText(ctx)}:${describe(a0, ctx.checker)}`,
        confidence: 1,
      };
    case "addBulk":
      return { kind: "queue-publish", operation: "publish", idempotent: false, target: receiverText(ctx), confidence: 1 };
    case "Worker":
      return { kind: "queue-consume", operation: "consume", idempotent: true, target: describe(a0, ctx.checker), confidence: 1 };
    default:
      return null;
  }
}

/** AWS SDK v3: client.send(new XCommand(input)); the command class decides the effect. */
function awsSend(ctx: SinkContext): SinkMatch | null {
  const cmd = args(ctx)[0];
  if (!cmd || !ts.isNewExpression(cmd)) return null;
  const ext = ctx.externalOf(cmd.expression);
  if (!ext) return null;
  const input = cmd.arguments?.[0];
  const prop = (name: string) => describe(property(input, name), ctx.checker);
  const command = ext.member;
  if (ext.pkg === "@aws-sdk/client-sqs") {
    if (/^SendMessage(Batch)?Command$/.test(command)) {
      const dedup = property(input, "MessageDeduplicationId") !== undefined;
      return { kind: "queue-publish", operation: "publish", idempotent: dedup, target: prop("QueueUrl"), confidence: 1 };
    }
    if (command === "ReceiveMessageCommand") {
      return { kind: "queue-consume", operation: "receive", idempotent: true, target: prop("QueueUrl"), confidence: 1 };
    }
    return null;
  }
  if (ext.pkg === "@aws-sdk/client-sns") {
    if (/^Publish(Batch)?Command$/.test(command)) {
      return { kind: "queue-publish", operation: "publish", idempotent: false, target: prop("TopicArn"), confidence: 1 };
    }
    return null;
  }
  if (ext.pkg === "@aws-sdk/client-s3") {
    const target = `s3:${prop("Bucket")}/${prop("Key")}`;
    if (/^(PutObject|CopyObject|DeleteObjects?|CompleteMultipartUpload)Command$/.test(command)) {
      const operation = command.startsWith("Delete") ? "delete" : "put";
      return { kind: "fs-write", operation, idempotent: true, target, confidence: 1 };
    }
    if (/^(GetObject|HeadObject|ListObjects(V2)?)Command$/.test(command)) {
      return { kind: "fs-read", operation: "get", idempotent: true, target, confidence: 1 };
    }
  }
  return null;
}

// ---------------------------------------------------------------- HTTP

const IDEMPOTENT_METHODS = new Set(["get", "head", "options", "put", "delete"]);

export function httpMatch(method: string | undefined, target: string): SinkMatch {
  if (method === undefined) return { kind: "http-out", operation: "request", idempotent: false, target, confidence: 0.6 };
  const m = method.toLowerCase();
  return { kind: "http-out", operation: m, idempotent: IDEMPOTENT_METHODS.has(m), target, confidence: 1 };
}

/** Method from an options object: "GET" when absent, undefined when not static. */
function methodOf(options: ts.Expression | undefined, ctx: SinkContext): string | undefined {
  if (!options) return "GET";
  if (!ts.isObjectLiteralExpression(options)) return undefined;
  const m = property(options, "method");
  return m ? staticText(m, ctx.checker) : "GET";
}

function fetchLike(ctx: SinkContext): SinkMatch | null {
  const [url, init] = args(ctx);
  return httpMatch(methodOf(init, ctx), describe(url, ctx.checker));
}

function axios(ctx: SinkContext): SinkMatch | null {
  const member = ctx.ext.member;
  const [a0, a1] = args(ctx);
  if (/^(get|delete|head|options|post|put|patch)$/.test(member)) return httpMatch(member, describe(a0, ctx.checker));
  if (member === "request" || /^(axios|Axios\w*)$/.test(member)) {
    if (a0 && staticText(a0, ctx.checker) !== undefined) return httpMatch(methodOf(a1, ctx), describe(a0, ctx.checker));
    return httpMatch(methodOf(a0, ctx), describe(property(a0, "url"), ctx.checker));
  }
  return null;
}

function nodeHttp(ctx: SinkContext): SinkMatch | null {
  const [a0, a1] = args(ctx);
  const target = ts.isObjectLiteralExpression(a0 ?? ctx.call) ? describe(property(a0, "hostname") ?? property(a0, "host"), ctx.checker) : describe(a0, ctx.checker);
  if (ctx.ext.member === "get") return httpMatch("GET", target);
  if (ctx.ext.member !== "request") return null;
  const options = a0 && ts.isObjectLiteralExpression(a0) ? a0 : a1 && ts.isObjectLiteralExpression(a1) ? a1 : undefined;
  return httpMatch(methodOf(options, ctx), target);
}

// ---------------------------------------------------------------- fs / process

const FS_WRITE = /^(writeFile|appendFile|createWriteStream|mkdir|mkdtemp|rm|rmdir|unlink|rename|copyFile|cp|truncate|write|writev|symlink|link|chmod|chown|utimes)(Sync)?$/;
const FS_READ = /^(readFile|readdir|createReadStream|stat|lstat|exists|access|realpath|readlink|open|opendir|read|readv)(Sync)?$/;
const FS_NON_IDEMPOTENT = /^(appendFile|write|writev|createWriteStream|mkdtemp)(Sync)?$/;

function fs(ctx: SinkContext): SinkMatch | null {
  const member = ctx.ext.member;
  const target = describe(args(ctx)[0], ctx.checker);
  const operation = member.replace(/Sync$/, "");
  if (FS_WRITE.test(member)) return { kind: "fs-write", operation, idempotent: !FS_NON_IDEMPOTENT.test(member), target, confidence: 1 };
  if (FS_READ.test(member)) return { kind: "fs-read", operation, idempotent: true, target, confidence: 1 };
  return null;
}

function childProcess(ctx: SinkContext): SinkMatch | null {
  return { kind: "process", operation: ctx.ext.member.replace(/Sync$/, ""), idempotent: false, target: describe(args(ctx)[0], ctx.checker), confidence: 1 };
}

// ---------------------------------------------------------------- catalog

const PRISMA = [".prisma", "@prisma/client", "prisma-lite"];
const FETCH_GLOBALS = ["global", "node", "bun-types", "undici-types"];

const CATALOG: readonly CatalogEntry[] = [
  { packages: ["pg", "mysql2", "mysql2/promise"], member: /^(query|execute)$/, classify: sqlArg(0) },
  { packages: PRISMA, member: /^\$(execute|query)Raw(Unsafe)?$/, classify: sqlArg(0) },
  { packages: PRISMA, member: /./, classify: table(PRISMA_OPS, receiverMember) },
  { packages: ["mongoose"], member: /./, classify: table(MONGOOSE_OPS, receiverText, MONGOOSE_UPSERT) },
  { packages: ["typeorm"], member: /^query$/, classify: sqlArg(0) },
  { packages: ["typeorm"], member: /./, classify: table(TYPEORM_OPS, receiverText) },
  { packages: ["knex", "drizzle-orm"], member: /^(raw|execute)$/, classify: sqlArg(0) },
  { packages: ["knex", "drizzle-orm"], member: /./, classify: table(CHAIN_OPS, chainTarget, chainUpsert) },
  { packages: ["ioredis", "redis", "@redis/client"], member: /./, classify: redis },
  { packages: ["kafkajs", "kafka-lite"], member: /^(send|sendBatch|run)$/, classify: kafka },
  { packages: ["amqplib"], member: /^(publish|sendToQueue|consume)$/, classify: amqp },
  { packages: ["bullmq"], member: /^(add|addBulk|Worker)$/, classify: bullmq },
  { packages: ["@nestjs/microservices"], member: /^(send|emit)$/, classify: nestClient },
  {
    packages: ["@smithy/smithy-client", "@aws-sdk/smithy-client", "@aws-sdk/client-sqs", "@aws-sdk/client-sns", "@aws-sdk/client-s3"],
    member: /^send$/,
    classify: awsSend,
  },
  { packages: ["axios"], member: /./, classify: axios },
  { packages: [...FETCH_GLOBALS, "node-fetch", "undici"], member: /^fetch$/, classify: fetchLike },
  { packages: ["undici"], member: /^request$/, classify: fetchLike },
  { packages: ["node:http", "node:https"], member: /^(request|get)$/, classify: nodeHttp },
  { packages: ["node:fs", "node:fs/promises"], member: /./, classify: fs },
  { packages: ["node:child_process"], member: /^(exec|execFile|spawn|fork)(Sync)?$/, classify: childProcess },
];

const BY_PACKAGE = new Map<string, CatalogEntry[]>();
for (const entry of CATALOG) {
  for (const pkg of entry.packages) {
    const list = BY_PACKAGE.get(pkg) ?? [];
    list.push(entry);
    BY_PACKAGE.set(pkg, list);
  }
}

/** First catalog entry for the call's package and member that classifies it, or null for calls without side effects. */
export function classifyCall(ctx: SinkContext): SinkMatch | null {
  for (const entry of BY_PACKAGE.get(ctx.ext.pkg) ?? []) {
    if (!entry.member.test(ctx.ext.member)) continue;
    const match = entry.classify(ctx);
    if (match) return match;
  }
  return null;
}
