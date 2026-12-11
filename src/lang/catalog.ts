import { classifySql, httpMatch, type SinkMatch } from "../extract/catalog.ts";
import { routeEntry } from "../extract/routes.ts";
import type { EffectKind, EntryPointKind } from "../model.ts";
import type { RulesConfig } from "../rules/config.ts";
import type { Arg } from "./args.ts";
import type { Language } from "./registry.ts";

/** A call as the matcher sees it, in any language. */
interface CallView {
  language: Language;
  /** Called name: "post" for requests.post(...). */
  callee: string;
  /** Receiver text, or null for a plain call. */
  receiver: string | null;
  /** External module the receiver is bound to by an import or a declared/inferred type ("requests"), or the package of a typed call. */
  receiverModule: string | null;
  /** Declared or inferred type name of the receiver ("JdbcTemplate", "Session"), when known. */
  receiverType?: string | null;
  /** External modules the file imports. */
  modules: readonly string[];
  args: readonly Arg[];
}

/** A decorator, annotation or registering call as the entry-point matcher sees it. */
export interface EntryView {
  language: Language;
  /** Name as written without "@": "router.post", "KafkaListener", "http.HandleFunc". */
  name: string;
  args: readonly Arg[];
  modules: readonly string[];
  /** Decorators of the class that owns a decorated method (for class-level route prefixes). */
  classDecorators: readonly { name: string; args: readonly Arg[] }[];
  /** Name of the decorated definition; "" for calls. */
  target: string;
  /** What the decorator is on: a function or method, a class, or nothing (a registering call). */
  on: "function" | "class" | "call";
}

type EffectMatch = SinkMatch;

export interface EntryMatch {
  kind: EntryPointKind;
  retryable: boolean;
  detail: string;
  /** For calls: index of the handler argument; negative counts from the end. */
  handler?: number;
}

interface EffectRule {
  languages: readonly Language[];
  member: RegExp;
  /** An external module the file imports must match; with bound, the module the receiver is bound to. */
  module?: RegExp;
  bound?: boolean;
  receiver?: RegExp;
  effect(c: CallView): EffectMatch | null;
}

interface EntryRule {
  languages: readonly Language[];
  pattern: "decorator" | "call";
  name: RegExp;
  module?: RegExp;
  entry(v: EntryView): EntryMatch[];
}

/** Custom rules from .skim-rules.yaml first, then the built-in rules; the first match wins for effects. */
export interface Catalog {
  effects: readonly EffectRule[];
  entries: readonly EntryRule[];
}

export function matchEffect(catalog: Catalog, c: CallView): EffectMatch | null {
  for (const r of catalog.effects) {
    if (!r.languages.includes(c.language) || !r.member.test(c.callee)) continue;
    if (r.module) {
      // a receiver bound to a module (by import or by its type) is checked against that module only
      const modules = c.receiverModule !== null ? [c.receiverModule] : r.bound ? [] : c.modules;
      if (!modules.some((m) => r.module!.test(m))) continue;
    }
    if (r.receiver && !((c.receiver !== null && r.receiver.test(c.receiver)) || (c.receiverType && r.receiver.test(c.receiverType)))) continue;
    const m = r.effect(c);
    if (m) return m;
  }
  return null;
}

export function matchEntries(catalog: Catalog, pattern: EntryRule["pattern"], v: EntryView): EntryMatch[] {
  for (const r of catalog.entries) {
    if (r.pattern !== pattern || !r.languages.includes(v.language) || !r.name.test(v.name)) continue;
    if (r.module && !v.modules.some((m) => r.module!.test(m))) continue;
    const out = r.entry(v);
    if (out.length > 0) return out;
  }
  return [];
}

// ---------------------------------------------------------------- argument helpers

const MAX_TARGET = 120;

function flat(text: string): string {
  const t = text.replace(/\s+/g, " ").trim();
  return t.length > MAX_TARGET ? `${t.slice(0, MAX_TARGET)}...` : t;
}

const positional = (c: { args: readonly Arg[] }) => c.args.filter((a) => a.name === null);
const named = (c: { args: readonly Arg[] }, ...names: string[]) => c.args.find((a) => a.name !== null && names.includes(a.name));

/** Display value of an argument: its static string, else its text. */
function argValue(a: Arg | undefined): string {
  return a === undefined ? "?" : flat(a.str ?? a.text);
}

/** Custom-rule target: the first positional argument, else the receiver. */
function defaultTarget(c: CallView): string {
  const first = positional(c)[0];
  return first ? argValue(first) : (c.receiver ?? "?");
}

function sql(a: Arg | undefined): EffectMatch {
  const text = a?.str ?? a?.strings[0];
  if (text === undefined || text === null) return { kind: "db-write", operation: "query", idempotent: false, target: "?", confidence: 0.5 };
  const m = classifySql(text);
  return { ...m, confidence: m.operation === "query" ? 0.5 : 1 };
}

/** First positional argument that is a static string (skips Go ctx and similar leading arguments). */
const firstString = (c: CallView) => positional(c).find((a) => a.str !== null);

const METHOD = /\b(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\b/i;

// ---------------------------------------------------------------- effects

const PY: readonly Language[] = ["python"];
const GO: readonly Language[] = ["go"];
const JAVA: readonly Language[] = ["java"];

const op = (kind: EffectKind, operation: string, idempotent: boolean, target: string, confidence = 1): EffectMatch => ({
  kind,
  operation,
  idempotent,
  target,
  confidence,
});

const HTTP_VERBS = /^(get|post|put|patch|delete|head|options|request)$/;

function pyHttp(c: CallView): EffectMatch {
  if (c.callee === "request") {
    const [m, url] = positional(c);
    return httpMatch(m?.str ?? named(c, "method")?.str ?? undefined, argValue(url ?? named(c, "url")));
  }
  return httpMatch(c.callee, argValue(positional(c)[0] ?? named(c, "url")));
}

const DJANGO_OPS: Record<string, [EffectKind, string, boolean]> = {
  create: ["db-write", "insert", false],
  bulk_create: ["db-write", "insert", false],
  update: ["db-write", "update", false],
  update_or_create: ["db-write", "upsert", true],
  get_or_create: ["db-write", "upsert", true],
  delete: ["db-write", "delete", true],
  get: ["db-read", "select", true],
  filter: ["db-read", "select", true],
  exclude: ["db-read", "select", true],
  all: ["db-read", "select", true],
  first: ["db-read", "select", true],
  count: ["db-read", "select", true],
  exists: ["db-read", "select", true],
};

function django(c: CallView): EffectMatch | null {
  const o = DJANGO_OPS[c.callee];
  if (!o) return null;
  // reads only on the manager itself, so filter(...).update(...) is one write, not a read and a write
  if (o[0] === "db-read" && !/\.objects$/.test(c.receiver!)) return null;
  const model = /(\w+)\.objects\b/.exec(c.receiver!)?.[1] ?? "?";
  return op(o[0], o[1], o[2], model);
}

/** Class name of an argument like Order(id=1), else its text. */
function modelOf(a: Arg | undefined): string {
  if (!a) return "?";
  return /^([\w.]+)\(/.exec(a.text)?.[1] ?? flat(a.text);
}

function sqlalchemy(c: CallView): EffectMatch | null {
  const a = positional(c)[0];
  switch (c.callee) {
    case "add":
    case "add_all":
      return op("db-write", "insert", false, modelOf(a));
    case "merge":
      return op("db-write", "upsert", true, modelOf(a));
    case "delete":
      return op("db-write", "delete", true, modelOf(a));
    case "query":
      return op("db-read", "select", true, modelOf(a));
    case "execute": {
      if (a && /^insert\(/.test(a.text)) {
        const upsert = /\.on_conflict_do_(nothing|update)\(|\.prefix_with\(\s*["']OR (IGNORE|REPLACE)/i.test(a.text);
        return op("db-write", upsert ? "upsert" : "insert", upsert, /^insert\(\s*([\w.]+)/.exec(a.text)?.[1] ?? "?");
      }
      if (a && /^update\(/.test(a.text)) return op("db-write", "update", false, /^update\(\s*([\w.]+)/.exec(a.text)?.[1] ?? "?");
      if (a && /^delete\(/.test(a.text)) return op("db-write", "delete", true, /^delete\(\s*([\w.]+)/.exec(a.text)?.[1] ?? "?");
      if (a && /^select\(/.test(a.text)) return op("db-read", "select", true, /^select\(\s*([\w.]+)/.exec(a.text)?.[1] ?? "?");
      return sql(a);
    }
    default:
      return null;
  }
}

function boto3(c: CallView): EffectMatch | null {
  const kw = (k: string) => argValue(named(c, k));
  const s3 = () => `s3:${kw("Bucket")}/${kw("Key")}`;
  switch (c.callee) {
    case "send_message":
    case "send_message_batch":
      return op("queue-publish", "publish", named(c, "MessageDeduplicationId") !== undefined, kw("QueueUrl"));
    case "receive_message":
      return op("queue-consume", "receive", true, kw("QueueUrl"));
    case "publish":
    case "publish_batch":
      return op("queue-publish", "publish", false, kw("TopicArn"));
    case "put_object":
    case "copy_object":
    case "upload_file":
    case "upload_fileobj":
      return op("fs-write", "put", true, c.callee.startsWith("upload") ? `s3:${argValue(positional(c)[1])}/${argValue(positional(c)[2])}` : s3());
    case "delete_object":
    case "delete_objects":
      return op("fs-write", "delete", true, s3());
    case "get_object":
    case "head_object":
    case "download_file":
      return op("fs-read", "get", true, s3());
    case "put_item":
      return op("db-write", "upsert", true, kw("TableName"));
    case "update_item":
      return op("db-write", "update", false, kw("TableName"));
    case "delete_item":
      return op("db-write", "delete", true, kw("TableName"));
    case "get_item":
    case "query":
    case "scan":
      return op("db-read", "select", true, kw("TableName"));
    default:
      return null;
  }
}

function pyKafka(c: CallView): EffectMatch | null {
  if (/^(send|send_and_wait|produce)$/.test(c.callee)) return op("queue-publish", "publish", false, argValue(positional(c)[0] ?? named(c, "topic")));
  if (/^(KafkaConsumer|AIOKafkaConsumer)$/.test(c.callee)) return op("queue-consume", "consume", true, argValue(positional(c)[0]));
  if (c.callee === "subscribe") return op("queue-consume", "consume", true, positional(c)[0]?.strings.join(",") || argValue(positional(c)[0]));
  return null;
}

function goHttp(c: CallView): EffectMatch | null {
  if (/^NewRequest(WithContext)?$/.test(c.callee)) {
    const [m, url] = positional(c).slice(c.callee.endsWith("Context") ? 1 : 0);
    return httpMatch(m?.str ?? METHOD.exec(m?.text ?? "")?.[1] ?? undefined, argValue(url));
  }
  const method = c.callee === "PostForm" ? "post" : c.callee.toLowerCase();
  return httpMatch(method, argValue(positional(c)[0]));
}

function goKafka(c: CallView): EffectMatch | null {
  const topic = c.args.map((a) => a.keys.Topic).find((t) => t !== undefined) ?? "?";
  if (/^(SendMessage|SendMessages|WriteMessages|Produce)$/.test(c.callee)) return op("queue-publish", "publish", false, topic);
  if (/^(ReadMessage|FetchMessage|ConsumePartition)$/.test(c.callee)) return op("queue-consume", "consume", true, c.callee === "ConsumePartition" ? argValue(positional(c)[0]) : topic);
  if (c.callee === "Consume") return op("queue-consume", "consume", true, positional(c)[1]?.strings.join(",") || "?");
  return null;
}

function restTemplate(c: CallView): EffectMatch | null {
  const url = argValue(positional(c)[0]);
  if (c.callee === "exchange") return httpMatch(METHOD.exec(positional(c)[1]?.text ?? "")?.[1], url);
  const m = /^(get|post|put|patch|delete)/.exec(c.callee)?.[1];
  return m ? httpMatch(m, url) : null;
}

const BUILTIN_EFFECTS: readonly EffectRule[] = [
  // Python
  { languages: PY, module: /^(requests|httpx)$/, bound: true, member: HTTP_VERBS, effect: pyHttp },
  { languages: PY, module: /^(requests|httpx|aiohttp)\b/, receiver: /(session|client)$/i, member: HTTP_VERBS, effect: pyHttp },
  {
    languages: PY,
    module: /^(sqlite3|psycopg2?|pymysql|MySQLdb|mysql\.connector|asyncpg|aiosqlite)\b/,
    member: /^(execute|executemany|executescript|fetch|fetchrow|fetchval)$/,
    effect: (c) => sql(positional(c)[0]),
  },
  { languages: PY, module: /^sqlalchemy\b/, receiver: /(session|db|conn|connection|engine)$/i, member: /^(add|add_all|merge|delete|query|execute)$/, effect: sqlalchemy },
  { languages: PY, receiver: /\w\.objects\b/, member: /^\w+$/, effect: django },
  { languages: PY, module: /^(boto3|aioboto3|botocore)\b/, member: /^\w+$/, effect: boto3 },
  { languages: PY, module: /^(kafka|confluent_kafka|aiokafka)\b/, member: /^(send|send_and_wait|produce|subscribe|KafkaConsumer|AIOKafkaConsumer)$/, effect: pyKafka },
  { languages: PY, member: /^(delay|apply_async)$/, receiver: /\w/, effect: (c) => op("queue-publish", "publish", false, `celery:${c.receiver}`) },
  { languages: PY, module: /^celery\b/, member: /^send_task$/, effect: (c) => op("queue-publish", "publish", false, `celery:${argValue(positional(c)[0])}`) },
  // Go
  { languages: GO, module: /^net\/http$/, bound: true, member: /^(Get|Head|Post|PostForm|NewRequest|NewRequestWithContext)$/, effect: goHttp },
  {
    languages: GO,
    module: /^(database\/sql|github\.com\/jmoiron\/sqlx|github\.com\/jackc\/pgx)/,
    member: /^(Exec|Query|QueryRow|Get|Select)(Context)?$/,
    effect: (c) => sql(firstString(c)),
  },
  {
    languages: GO,
    module: /(IBM|Shopify)\/sarama|segmentio\/kafka-go|confluent-kafka-go/,
    member: /^(SendMessage|SendMessages|WriteMessages|Produce|ReadMessage|FetchMessage|ConsumePartition|Consume)$/,
    effect: goKafka,
  },
  // Java
  {
    languages: JAVA,
    module: /^org\.springframework\.jdbc\b/,
    member: /^(update|batchUpdate|execute|query|queryForObject|queryForList|queryForMap|queryForRowSet)$/,
    effect: (c) => sql(positional(c)[0]),
  },
  { languages: JAVA, module: /^org\.springframework\.web\.client\b/, member: /^(getFor\w+|postFor\w+|put|patchForObject|delete|exchange)$/, effect: restTemplate },
  {
    languages: JAVA,
    module: /^org\.springframework\.web\.reactive\.function\.client\b/,
    member: /^(get|post|put|patch|delete)$/,
    effect: (c) => (c.args.length === 0 ? httpMatch(c.callee, "?") : null),
  },
  { languages: JAVA, module: /^org\.springframework\.kafka\b/, member: /^send$/, effect: (c) => op("queue-publish", "publish", false, argValue(positional(c)[0])) },
];

// ---------------------------------------------------------------- entry points

function joinPath(prefix: string, path: string): string {
  const p = `/${[prefix, path].map((s) => s.replace(/^\/+|\/+$/g, "")).filter((s) => s !== "").join("/")}`;
  return p;
}

function pyRoute(v: EntryView): EntryMatch[] {
  const verb = v.name.slice(v.name.lastIndexOf(".") + 1);
  const path = positional(v)[0]?.str ?? named(v, "path", "rule")?.str;
  if (path === undefined || path === null) return [];
  const methods = verb === "route" || verb === "api_route" ? (named(v, "methods")?.strings ?? ["GET"]) : [verb];
  return (methods.length > 0 ? methods : ["GET"]).map((m) => routeEntry(m, path));
}

/** Path of a Spring mapping annotation: its value/path, positional or keyed, first of an array. */
function springPath(args: readonly Arg[]): string {
  const a = positional({ args })[0] ?? named({ args }, "value", "path");
  return a?.str ?? a?.strings[0] ?? "";
}

function springRoute(v: EntryView): EntryMatch[] {
  if (v.on !== "function") return [];
  const prefix = v.classDecorators.find((d) => /(^|\.)RequestMapping$/.test(d.name));
  const path = joinPath(prefix ? springPath(prefix.args) : "", springPath(v.args));
  const verb = /(\w+)Mapping$/.exec(v.name)![1]!;
  const method = verb === "Request" ? (METHOD.exec(named(v, "method")?.text ?? "")?.[1] ?? "ALL") : verb;
  return [routeEntry(method, path)];
}

function listener(prefix: string, keys: string[]) {
  return (v: EntryView): EntryMatch[] => {
    const a = named(v, ...keys) ?? positional(v)[0];
    const names = a ? (a.strings.length > 0 ? a.strings : [a.text]) : ["?"];
    return [{ kind: "queue", retryable: true, detail: `${prefix}:${names.join(",")}` }];
  };
}

/** Go routes: "POST /path" patterns (Go 1.22 ServeMux) or a router method named after the verb. */
function goRoute(v: EntryView): EntryMatch[] {
  const pattern = positional(v)[0]?.str;
  if (pattern === undefined || pattern === null) return [];
  const verb = v.name.slice(v.name.lastIndexOf(".") + 1);
  const m = /^([A-Z]+)\s+(\S+)$/.exec(pattern);
  if (/^Handle(Func)?$/.test(verb)) return [{ ...(m ? routeEntry(m[1]!, m[2]!) : routeEntry("ALL", pattern)), handler: -1 }];
  return [{ ...routeEntry(verb === "Any" ? "ALL" : verb, pattern), handler: -1 }];
}

const TSJS: readonly Language[] = ["typescript", "javascript"];

/**
 * Members a framework or the runtime calls by name: Angular, React class components, NestJS, Web Components and Lit
 * lifecycle hooks, JS protocol methods, Java/Kotlin entry and serialization hooks, Android activity callbacks, C#
 * object and disposal methods. The unused-member rule never flags them; Python dunder methods are matched by shape.
 */
export const LIFECYCLE_MEMBERS: ReadonlySet<string> = new Set([
  "ngOnInit", "ngOnChanges", "ngDoCheck", "ngAfterContentInit", "ngAfterContentChecked", "ngAfterViewInit", "ngAfterViewChecked", "ngOnDestroy",
  "render", "componentDidMount", "componentDidUpdate", "componentWillUnmount", "shouldComponentUpdate", "getSnapshotBeforeUpdate", "componentDidCatch",
  "getDerivedStateFromProps", "getDerivedStateFromError", "state", "defaultProps", "propTypes", "contextType", "displayName",
  "onModuleInit", "onModuleDestroy", "onApplicationBootstrap", "beforeApplicationShutdown", "onApplicationShutdown",
  "connectedCallback", "disconnectedCallback", "attributeChangedCallback", "adoptedCallback", "observedAttributes",
  "firstUpdated", "updated", "willUpdate", "shouldUpdate", "styles", "properties",
  "toString", "toJSON", "valueOf", "then",
  "main", "equals", "hashCode", "finalize", "readObject", "writeObject", "readResolve", "writeReplace", "readObjectNoData", "serialVersionUID", "close", "run", "call", "compareTo",
  "onCreate", "onStart", "onResume", "onPause", "onStop", "onDestroy", "onRestart", "onCreateView", "onViewCreated", "onDestroyView", "onSaveInstanceState",
  "Main", "ToString", "Equals", "GetHashCode", "Dispose", "DisposeAsync", "Finalize",
]);

/** NestJS @Controller("orders") + @Post(":id") on a method. */
function nestRoute(v: EntryView): EntryMatch[] {
  if (v.on !== "function") return [];
  const controller = v.classDecorators.find((d) => d.name === "Controller");
  const prefix = controller ? (positional(controller)[0]?.str ?? named(controller, "path")?.str ?? positional(controller)[0]?.keys.path ?? "") : "";
  const method = v.name === "All" ? "ALL" : v.name;
  return [routeEntry(method, joinPath(prefix, positional(v)[0]?.str ?? ""))];
}

const BUILTIN_ENTRIES: readonly EntryRule[] = [
  { languages: TSJS, pattern: "decorator", name: /^(Get|Post|Put|Patch|Delete|Head|Options|All)$/, module: /^@nestjs\/common$/, entry: nestRoute },
  {
    languages: TSJS,
    pattern: "decorator",
    name: /^(MessagePattern|EventPattern)$/,
    module: /^@nestjs\/microservices$/,
    entry: (v) => [{ kind: "queue", retryable: true, detail: `nest:${argValue(positional(v)[0])}` }],
  },
  {
    languages: PY,
    pattern: "decorator",
    name: /^[\w.]+\.(route|api_route|get|post|put|patch|delete|head|options)$/,
    module: /^(flask|fastapi|starlette|quart|sanic)\b/,
    entry: pyRoute,
  },
  { languages: PY, pattern: "decorator", name: /^(shared_task|[\w.]+\.task)$/, entry: (v) => [{ kind: "queue", retryable: true, detail: `celery:${v.target}` }] },
  {
    languages: PY,
    pattern: "call",
    name: /^(path|re_path|url)$/,
    module: /^django\b/,
    entry: (v) => {
      const p = positional(v)[0]?.str;
      return p === undefined || p === null ? [] : [{ ...routeEntry("ALL", joinPath("", p.replace(/^\^|\$$/g, ""))), handler: 1 }];
    },
  },
  { languages: GO, pattern: "call", name: /^([\w.]+\.)?(HandleFunc|Handle)$/, module: /^(net\/http|github\.com\/gorilla\/mux)$/, entry: goRoute },
  {
    languages: GO,
    pattern: "call",
    name: /^[\w.]+\.(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS|Any|Get|Post|Put|Patch|Delete|Head|Options)$/,
    module: /gin-gonic\/gin|labstack\/echo|go-chi\/chi|gofiber\/fiber/,
    entry: goRoute,
  },
  { languages: JAVA, pattern: "decorator", name: /^(Get|Post|Put|Patch|Delete|Request)Mapping$/, module: /^org\.springframework\b/, entry: springRoute },
  { languages: JAVA, pattern: "decorator", name: /^KafkaListener$/, module: /^org\.springframework\.kafka\b/, entry: listener("kafka", ["topics", "topicPattern"]) },
  { languages: JAVA, pattern: "decorator", name: /^RabbitListener$/, module: /^org\.springframework\.amqp\b/, entry: listener("amqp", ["queues"]) },
];

/** The catalog for a rules config: custom effects and entry points first, then the built-ins. */
export function compileCatalog(config: Pick<RulesConfig, "effects" | "entryPoints">): Catalog {
  const effects: EffectRule[] = config.effects.map((r) => ({
    languages: [r.language],
    module: new RegExp(r.module),
    member: new RegExp(r.member),
    effect: (c) => op(r.kind, r.operation, r.idempotent, defaultTarget(c)),
  }));
  const entries: EntryRule[] = config.entryPoints.map((r) => ({
    languages: [r.language],
    pattern: r.pattern,
    name: new RegExp(r.name),
    entry: (v) => {
      const first = positional(v)[0];
      const what = first ? argValue(first) : v.target;
      return [{ kind: r.kind, retryable: r.retryable, detail: `${v.name} ${what}`.trim(), handler: -1 }];
    },
  }));
  return { effects: [...effects, ...BUILTIN_EFFECTS], entries: [...entries, ...BUILTIN_ENTRIES] };
}
