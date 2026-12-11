import type { Language } from "../lang/registry.ts";
import type { CompiledTaint, SanitizerMatcher, SinkMatcher, SourceMatcher, TaintRuleInfo } from "../slice/taint-model.ts";
import type { RulesConfig } from "./config.ts";

/** Languages with taint analysis: TS/JS through the compiler, Python, Go and Java through tree-sitter scopes; both follow project calls. */
const TS = new Set<Language>(["typescript", "javascript"]);
const PY = new Set<Language>(["python"]);
const GO = new Set<Language>(["go"]);
const JAVA = new Set<Language>(["java"]);

const BUILTIN_TAINT_RULES: readonly TaintRuleInfo[] = [
  { id: "sql-injection", severity: "error", title: "SQL injection: untrusted input is built into a SQL string" },
  { id: "command-injection", severity: "error", title: "Command injection: untrusted input reaches a shell command" },
  { id: "code-injection", severity: "error", title: "Code injection: untrusted input is evaluated as code" },
  { id: "path-traversal", severity: "error", title: "Path traversal: untrusted input selects a file path" },
  { id: "open-redirect", severity: "warning", title: "Open redirect: untrusted input selects the redirect target" },
  { id: "ssrf", severity: "error", title: "SSRF: untrusted input selects the URL of an outbound request" },
  { id: "xss", severity: "error", title: "XSS: untrusted input is written as HTML" },
  { id: "deserialization", severity: "error", title: "Unsafe deserialization of untrusted input" },
];

const ALL = BUILTIN_TAINT_RULES.map((r) => r.id);
const URL_RULES = ["path-traversal", "open-redirect", "ssrf"];

const src = (languages: ReadonlySet<Language>, pattern: RegExp): SourceMatcher => ({ languages, pattern, rules: ALL });
const sink = (rule: string, languages: ReadonlySet<Language>, m: Omit<SinkMatcher, "rule" | "languages" | "args"> & { args?: readonly number[] | null }): SinkMatcher => ({
  rule,
  languages,
  args: m.args === undefined ? [0] : m.args,
  ...m,
});
const clean = (languages: ReadonlySet<Language>, rules: readonly string[], m: { pattern?: RegExp; module?: RegExp; member?: RegExp }): SanitizerMatcher => ({ languages, rules, ...m });

/** Access chains and calls whose value comes from the request; chains are normalized ("a?.b" -> "a.b", calls dropped). */
const SOURCES: SourceMatcher[] = [
  // Express, Fastify, Next.js API routes, Koa, Hono, Next.js route handlers
  src(TS, /^(req|request)\.(body|query|params|headers|cookies|signedCookies|url|originalUrl|path)\b/),
  src(TS, /^ctx\.(request\.(body|query|headers|url)|query|params|headers|url|cookies\.get)\b/),
  src(TS, /^c\.req\.(query|queries|param|json|header|parseBody|formData|text)\b/),
  src(TS, /^(req|request)\.(json|formData|text|nextUrl)\b/),
  src(TS, /^(searchParams|url\.searchParams)\.(get|getAll)$/),
  // Flask, Django, FastAPI Request
  src(PY, /^request\.(args|form|values|json|get_json|get_data|data|files|cookies|headers|GET|POST|body|COOKIES|META|FILES|query_params|path_params)\b/),
  // net/http, gin, echo
  src(GO, /^r\.(URL\.Query|URL\.Path|URL\.RawQuery|FormValue|PostFormValue|Form|PostForm|Header\.Get|Body|Cookie)\b/),
  src(GO, /^c\.(Query|DefaultQuery|Param|PostForm|DefaultPostForm|GetHeader|QueryParam|FormValue)\b/),
  // servlets
  src(
    JAVA,
    /^request\.(getParameter|getParameterValues|getParameterMap|getParameterNames|getHeader|getHeaders|getHeaderNames|getQueryString|getInputStream|getReader|getCookies|getRequestURI|getPathInfo|getServletPath)\b/,
  ),
];

const PARAM_SOURCES: CompiledTaint["paramSources"] = [
  { languages: TS, decorator: /^(Body|Query|Param|Headers|Req|Request)$/, rules: ALL },
  { languages: JAVA, decorator: /^(RequestParam|RequestBody|PathVariable|RequestHeader|CookieValue|ModelAttribute)$/, rules: ALL },
  // FastAPI: every parameter of a route function, except dependencies (Depends) — matched on the route decorator
  { languages: PY, decorator: /^\w+\.(get|post|put|patch|delete|api_route)$/, rules: ALL },
];

const SINKS: SinkMatcher[] = [
  // TS/JS
  sink("sql-injection", TS, { module: /./, member: /^(query|execute|raw|\$queryRawUnsafe|\$executeRawUnsafe|unsafe)$/ }),
  sink("command-injection", TS, { module: /^(node:)?child_process$/, member: /^(exec|execSync)$/ }),
  sink("command-injection", TS, { module: /^(node:)?child_process$/, member: /^(spawn|spawnSync|execFile|execFileSync)$/, args: null, when: /shell\s*:\s*true/ }),
  sink("code-injection", TS, { pattern: /^((globalThis|window)\.)?eval$/ }),
  sink("code-injection", TS, { pattern: /^Function$/, args: null }),
  sink("code-injection", TS, { module: /^(node:)?vm$/, member: /^(runInNewContext|runInThisContext|runInContext|compileFunction|Script)$/ }),
  sink("path-traversal", TS, {
    module: /^(node:)?fs(\/promises)?$|^fs-extra$/,
    member: /^(readFile|readFileSync|writeFile|writeFileSync|appendFile|appendFileSync|createReadStream|createWriteStream|unlink|unlinkSync|rm|rmSync|readdir|readdirSync|open|openSync)$/,
  }),
  // with a root option, Express and @fastify/static refuse paths that leave the root
  sink("path-traversal", TS, { pattern: /(^|\.)(res|reply)\.(sendFile|download)$/, unless: /\broot\s*:/ }),
  sink("open-redirect", TS, { pattern: /(^|\.)(res|reply|ctx|response|NextResponse)\.redirect$/, args: null, fixedOriginSafe: true }),
  sink("open-redirect", TS, { pattern: /(^|\.)res\.location$/, fixedOriginSafe: true }),
  sink("open-redirect", TS, { pattern: /(^|\.)(res|reply|ctx)\.(setHeader|header|set)$/, args: [1], when: /\(\s*["'`]location["'`]/i, fixedOriginSafe: true }),
  sink("ssrf", TS, { pattern: /^((globalThis|window)\.)?fetch$/, fixedOriginSafe: true }),
  sink("ssrf", TS, { module: /^(axios|got|node-fetch|undici|needle|superagent|ky)$/, fixedOriginSafe: true }),
  sink("ssrf", TS, { module: /^(node:)?https?$/, member: /^(get|request)$/, fixedOriginSafe: true }),
  sink("xss", TS, { property: /^(innerHTML|outerHTML)$/ }),
  sink("xss", TS, { jsxAttribute: /^dangerouslySetInnerHTML$/ }),
  sink("xss", TS, { pattern: /(^|\.)document\.write(ln)?$/ }),
  sink("xss", TS, { pattern: /\.insertAdjacentHTML$/, args: [1] }),
  sink("deserialization", TS, { module: /^node-serialize$/, member: /^unserialize$/ }),
  // Python
  sink("sql-injection", PY, { pattern: /(^|\.)(execute|executemany|executescript|raw|mogrify)$/ }),
  sink("command-injection", PY, { pattern: /^(os\.(system|popen)|commands\.getoutput)$/ }),
  sink("command-injection", PY, { pattern: /^subprocess\.(run|call|Popen|check_output|check_call)$/, when: /shell\s*=\s*True/ }),
  sink("code-injection", PY, { pattern: /^(eval|exec)$/ }),
  sink("deserialization", PY, { pattern: /^(pickle|cPickle|marshal|dill)\.loads?$|^yaml\.unsafe_load$/ }),
  sink("deserialization", PY, { pattern: /^yaml\.load$/, unless: /SafeLoader/ }),
  sink("path-traversal", PY, { pattern: /^(open|io\.open|send_file|os\.(remove|unlink|rmdir))$/ }),
  sink("ssrf", PY, { pattern: /^(requests|httpx)\.(get|post|put|patch|delete|head|request)$|^urllib\.request\.urlopen$/, fixedOriginSafe: true }),
  sink("open-redirect", PY, { pattern: /^(redirect|HttpResponseRedirect|RedirectResponse)$/, fixedOriginSafe: true }),
  // Go
  sink("sql-injection", GO, { pattern: /(^|\.)(Query|QueryRow|Exec)$/ }),
  sink("sql-injection", GO, { pattern: /(^|\.)(QueryContext|QueryRowContext|ExecContext)$/, args: [1] }),
  sink("command-injection", GO, { pattern: /^exec\.Command$/, args: [], argv: { from: 0, spread: true } }),
  sink("command-injection", GO, { pattern: /^exec\.CommandContext$/, args: [], argv: { from: 1, spread: true } }),
  sink("ssrf", GO, { pattern: /^http\.(Get|Post|Head|NewRequest|NewRequestWithContext)$/, args: null, fixedOriginSafe: true }),
  sink("path-traversal", GO, { pattern: /^(os\.(Open|OpenFile|ReadFile|WriteFile|Create|Remove|RemoveAll)|ioutil\.ReadFile|http\.ServeFile)$/, args: null }),
  sink("open-redirect", GO, { pattern: /^http\.Redirect$/, args: [2], fixedOriginSafe: true }),
  // Java
  sink("sql-injection", JAVA, { pattern: /(^|\.)(executeQuery|executeUpdate|executeLargeUpdate|execute|prepareStatement|prepareCall|addBatch|createQuery|createNativeQuery)$/ }),
  sink("sql-injection", JAVA, { module: /^org\.springframework\.jdbc\b/, member: /^(update|query|queryForObject|queryForList|queryForMap|queryForRowSet|queryForStream|batchUpdate)$/ }),
  // Runtime.exec(command or argv, env, dir): a tainted environment is injectable too
  sink("command-injection", JAVA, { module: /^java\.lang$/, member: /^exec$/, args: [1], argv: { from: 0, spread: false } }),
  // getRuntime() returns an untyped external value: the call chain names it
  sink("command-injection", JAVA, { pattern: /^Runtime\.getRuntime\.exec$/, args: [1], argv: { from: 0, spread: false } }),
  sink("command-injection", JAVA, { pattern: /^ProcessBuilder$/, args: [], argv: { from: 0, spread: true } }),
  sink("command-injection", JAVA, { module: /^java\.lang$/, member: /^command$/, args: [], argv: { from: 0, spread: true } }),
  sink("path-traversal", JAVA, { pattern: /^(File|FileInputStream|FileReader|FileOutputStream|Paths\.get|Path\.of)$/, args: null }),
  sink("ssrf", JAVA, { pattern: /^URL$/, fixedOriginSafe: true }),
  sink("open-redirect", JAVA, { pattern: /(^|\.)sendRedirect$/, fixedOriginSafe: true }),
  // the servlet response body and a JSP page's writer
  sink("xss", JAVA, { pattern: /(^|\.)(getWriter|getOutputStream|getOut)\.(print|println|write|printf|format|append)$/, args: null }),
];

const SANITIZERS: SanitizerMatcher[] = [
  clean(TS, ALL, { pattern: /^(parseInt|parseFloat|Number|Boolean|Math\.\w+)$/ }),
  clean(TS, ["path-traversal"], { module: /^(node:)?path$/, member: /^basename$/ }),
  clean(TS, ["xss", "open-redirect", "path-traversal"], { pattern: /^encodeURIComponent$/ }),
  clean(TS, ["xss"], { module: /^(escape-html|he|dompurify|isomorphic-dompurify|sanitize-html|xss)$/ }),
  clean(TS, ALL, { module: /^validator$/ }),
  clean(TS, ALL, { module: /^zod$/, member: /^(parse|safeParse|parseAsync|safeParseAsync)$/ }),
  clean(TS, ["sql-injection"], { module: /^(mysql2?|pg-format|sqlstring)$/, member: /^(escape|escapeId|format)$/ }),
  clean(TS, ["command-injection"], { module: /^shell-quote$/, member: /^quote$/ }),
  clean(PY, ALL, { pattern: /^(int|float|bool|len|uuid\.UUID)$/ }),
  clean(PY, ["path-traversal"], { pattern: /^(os\.path\.basename|secure_filename|werkzeug\.utils\.secure_filename)$/ }),
  clean(PY, ["command-injection"], { pattern: /^(shlex\.quote|pipes\.quote)$/ }),
  clean(PY, ["xss"], { pattern: /^(escape|html\.escape|markupsafe\.escape|bleach\.clean)$/ }),
  // Django URL reversal builds a path of this app from a route name: never another origin
  clean(PY, ["open-redirect", "ssrf"], { pattern: /^(reverse|reverse_lazy|resolve_url|urls\.reverse|django\.urls\.reverse)$/ }),
  clean(GO, ALL, { pattern: /^strconv\.(Atoi|ParseInt|ParseUint|ParseFloat|ParseBool)$/ }),
  clean(GO, ["path-traversal"], { pattern: /^(filepath|path)\.Base$/ }),
  clean(GO, ["xss", "open-redirect"], { pattern: /^(html\.EscapeString|url\.QueryEscape|url\.PathEscape|template\.HTMLEscapeString)$/ }),
  clean(JAVA, ALL, { pattern: /^(Integer\.(parseInt|valueOf)|Long\.(parseLong|valueOf)|UUID\.fromString|Boolean\.parseBoolean)$/ }),
  clean(JAVA, ["path-traversal"], { pattern: /^FilenameUtils\.getName$/ }),
  clean(JAVA, ["xss"], { pattern: /^(StringEscapeUtils\.escapeHtml4?|HtmlUtils\.htmlEscape|Encode\.forHtml\w*|ESAPI\.encoder\.encodeForHTML(Attribute)?)$/ }),
];

/** Built-in sources, sinks and sanitizers plus the custom taint rules of .skim-rules.yaml (a custom id equal to a built-in one extends it). */
export function compileTaint(config: Pick<RulesConfig, "taint">): CompiledTaint {
  const rules = new Map(BUILTIN_TAINT_RULES.map((r) => [r.id, r]));
  const sources = [...SOURCES];
  const sinks = [...SINKS];
  const sanitizers = [...SANITIZERS];
  for (const c of config.taint) {
    const prior = rules.get(c.id);
    rules.set(c.id, { id: c.id, severity: c.severity, title: c.title ?? prior?.title ?? `Untrusted input reaches a ${c.id} sink` });
    const base = (m: { language?: Language | undefined; pattern?: string | undefined; module?: string | undefined; member?: string | undefined }) => ({
      languages: m.language === undefined ? null : new Set<Language>([m.language]),
      ...(m.pattern !== undefined ? { pattern: new RegExp(m.pattern) } : {}),
      ...(m.module !== undefined ? { module: new RegExp(m.module) } : {}),
      ...(m.member !== undefined ? { member: new RegExp(m.member) } : {}),
    });
    for (const s of c.sources) sources.push({ ...base(s), rules: [c.id] });
    for (const s of c.sinks) sinks.push({ ...base(s), rule: c.id, args: s.arg === undefined ? null : [s.arg] });
    for (const s of c.sanitizers) sanitizers.push({ ...base(s), rules: [c.id] });
  }
  // custom matchers first: the first matching sanitizer or source decides
  return {
    rules,
    sources: [...sources.slice(SOURCES.length), ...SOURCES],
    sinks,
    sanitizers: [...sanitizers.slice(SANITIZERS.length), ...SANITIZERS],
    paramSources: PARAM_SOURCES,
    membershipGuard: [...rules.keys()],
    prefixGuard: URL_RULES,
  };
}
