import type { Language } from "../lang/registry.ts";
import type { CompiledTaint, SanitizerMatcher, SinkMatcher, SourceMatcher, TaintRuleInfo } from "../slice/taint-model.ts";
import type { RulesConfig } from "./config.ts";

/**
 * Languages with taint analysis: TS/JS through the compiler; Python, Go, Java, Rust, C#, Kotlin, Ruby, PHP, Swift,
 * Scala, Dart, C and C++ through tree-sitter scopes; both follow project calls.
 */
const TS = new Set<Language>(["typescript", "javascript"]);
const PY = new Set<Language>(["python"]);
const GO = new Set<Language>(["go"]);
const JAVA = new Set<Language>(["java"]);
const RUST = new Set<Language>(["rust"]);
const CS = new Set<Language>(["csharp"]);
const KT = new Set<Language>(["kotlin"]);
const RB = new Set<Language>(["ruby"]);
const PHP = new Set<Language>(["php"]);
const SWIFT = new Set<Language>(["swift"]);
const SCALA = new Set<Language>(["scala"]);
const DART = new Set<Language>(["dart"]);
/** C and C++ share libc and POSIX (C files parse with the C++ grammar). */
const C = new Set<Language>(["c", "cpp"]);
const CPP = new Set<Language>(["cpp"]);
/** Java, Kotlin and Scala share the JDK and Spring. */
const JVM = new Set<Language>(["java", "kotlin", "scala"]);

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
  // servlets (Java and Kotlin)
  src(
    JVM,
    /^request\.(getParameter|getParameterValues|getParameterMap|getParameterNames|getHeader|getHeaders|getHeaderNames|getQueryString|getInputStream|getReader|getCookies|getRequestURI|getPathInfo|getServletPath)\b/,
  ),
  // Ktor
  src(KT, /^call\.(parameters|receive|receiveText|receiveParameters|receiveMultipart|receiveNullable|request\.(queryParameters|headers|cookies|uri|queryString))\b/),
  // ASP.NET Core
  src(CS, /^((HttpContext|context|ctx|httpContext)\.)?Request\.(Query|Form|Headers|Cookies|Body|Path|QueryString|RouteValues|ReadFormAsync)\b/),
  // actix-web HttpRequest
  src(RUST, /^(req|request)\.(match_info|query_string|headers|uri|cookie|path)\b/),
  // Rails and Sinatra
  src(RB, /^(params|cookies|request\.(params|body|query_string|headers|env|path|url|fullpath|cookies|GET|POST|raw_post|query_parameters|request_parameters))\b/),
  // superglobals, Laravel and Symfony requests
  src(PHP, /^\$_(GET|POST|REQUEST|COOKIE|FILES|SERVER)$/),
  src(PHP, /^(\$request|request|Request)\.(input|query|post|get|all|only|except|cookie|header|route|json|getContent|file|toArray)$/),
  src(PHP, /^\$request\.(query|request|cookies|headers|files|attributes)\.(get|all)$/),
  // Vapor
  src(SWIFT, /^req\.(query|content|parameters|headers|body|url|cookies)\b/),
  // Play, Akka HTTP, Scalatra
  src(SCALA, /^request\.(getQueryString|queryString|body|headers|cookies|uri|path|rawQueryString|session)\b/),
  src(SCALA, /^params\.(get|getOrElse|apply)$|^params$/),
  { languages: SCALA, pattern: /^(parameter|parameters|formField|formFields|headerValueByName|optionalHeaderValueByName|entity|path)$/, rules: ALL, block: true },
  // shelf, dart:io HttpRequest
  src(DART, /^(request|req)\.(url\.(queryParameters|queryParametersAll|query|path|pathSegments)|uri\.(queryParameters|queryParametersAll|query|path|pathSegments)|requestedUri|headers|readAsString|read|params|cookies)\b/),
  src(DART, /^stdin\.readLineSync$/),
  // the environment, standard input and sockets
  src(C, /^(std\.)?(getenv|secure_getenv|cin)$/),
  { languages: C, pattern: /^(std\.)?(fgets|gets)$/, rules: ALL, fills: [0] },
  { languages: C, pattern: /^(recv|recvfrom|read)$/, rules: ALL, fills: [1] },
  { languages: C, pattern: /^std\.getline$/, rules: ALL, fills: [1] },
  { languages: C, pattern: /^(std\.)?scanf$/, rules: ALL, fills: [1, 2, 3, 4, 5] },
];

const PARAM_SOURCES: CompiledTaint["paramSources"] = [
  { languages: TS, decorator: /^(Body|Query|Param|Headers|Req|Request)$/, rules: ALL },
  { languages: JVM, decorator: /^(RequestParam|RequestBody|PathVariable|RequestHeader|CookieValue|ModelAttribute)$/, rules: ALL },
  { languages: CS, decorator: /^(FromQuery|FromBody|FromRoute|FromForm|FromHeader)(Attribute)?$/, rules: ALL },
  // axum and actix-web extractors: the base name of the parameter's generic type (Query<T>, web::Json<T>)
  { languages: RUST, decorator: /^(Query|Path|Json|Form|Multipart|RawQuery)$/, rules: ALL },
  { languages: PHP, decorator: /^(MapQueryParameter|MapQueryString|MapRequestPayload)$/, rules: ALL },
  // the command line arguments of main
  { languages: C, decorator: /^main\.argv$/, rules: ALL },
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
  // Kotlin: JDBC and the JDK as in Java, Spring JdbcTemplate, Exposed, Ktor
  sink("sql-injection", KT, { pattern: /(^|\.)(executeQuery|executeUpdate|executeLargeUpdate|execute|prepareStatement|prepareCall|addBatch|createQuery|createNativeQuery)$/ }),
  sink("sql-injection", KT, { pattern: /(^|\.)jdbcTemplate\.(update|query|queryForObject|queryForList|queryForMap|queryForRowSet|queryForStream|batchUpdate)$/i }),
  sink("sql-injection", KT, { module: /^org\.springframework\.jdbc\b/, member: /^(update|query|queryForObject|queryForList|queryForMap|queryForRowSet|queryForStream|batchUpdate)$/ }),
  sink("sql-injection", KT, { pattern: /^exec$/ }),
  sink("command-injection", KT, { pattern: /^Runtime\.getRuntime\.exec$/, args: [1], argv: { from: 0, spread: false } }),
  sink("command-injection", KT, { pattern: /^ProcessBuilder$/, args: [], argv: { from: 0, spread: true } }),
  sink("path-traversal", KT, { pattern: /^(File|FileInputStream|FileReader|FileOutputStream|Paths\.get|Path\.of)$/, args: null }),
  sink("ssrf", KT, { pattern: /^URL$/, fixedOriginSafe: true }),
  sink("ssrf", KT, { pattern: /(^|\.)(client|httpClient)\.(get|post|put|patch|delete|request)$/, fixedOriginSafe: true }),
  sink("open-redirect", KT, { pattern: /(^|\.)(sendRedirect|respondRedirect)$/, fixedOriginSafe: true }),
  sink("xss", KT, { pattern: /(^|\.)call\.respondText$/, when: /ContentType\.Text\.Html/ }),
  sink("xss", KT, { pattern: /(^|\.)(getWriter|getOutputStream)\.(print|println|write|printf|format|append)$/, args: null }),
  // C#: ADO.NET, EF Core, Dapper
  sink("sql-injection", CS, { pattern: /^(SqlCommand|SqliteCommand|NpgsqlCommand|MySqlCommand|OracleCommand|OleDbCommand|OdbcCommand|SqlDataAdapter)$/ }),
  sink("sql-injection", CS, { pattern: /(^|\.)(ExecuteSqlRaw|ExecuteSqlRawAsync|FromSqlRaw|SqlQueryRaw)$/ }),
  sink("sql-injection", CS, { pattern: /(^|\.)_?(conn|connection|db|dbConnection)\.(Query|QueryAsync|QueryFirst\w*|QuerySingle\w*|QueryMultiple\w*|Execute|ExecuteAsync|ExecuteScalar\w*|ExecuteReader\w*)$/i }),
  sink("command-injection", CS, { pattern: /^(Process\.Start|ProcessStartInfo)$/ }),
  sink("command-injection", CS, { pattern: /^(Process\.Start|ProcessStartInfo)$/, args: [1], when: /^(new\s+)?(Process\.Start|ProcessStartInfo)\s*\(\s*@?"(cmd(\.exe)?|powershell(\.exe)?|pwsh(\.exe)?|(\/usr)?\/bin\/(ba|z)?sh|(ba|z)?sh)"/i }),
  sink("path-traversal", CS, {
    pattern: /^(File\.(ReadAllText|ReadAllBytes|ReadAllLines|ReadLines|WriteAllText|WriteAllBytes|WriteAllLines|AppendAllText|Open|OpenRead|OpenWrite|OpenText|Delete|Create|Copy|Move)|Directory\.(Delete|GetFiles|EnumerateFiles|CreateDirectory)|FileStream|StreamReader|StreamWriter|FileInfo|PhysicalFile)$/,
  }),
  sink("ssrf", CS, { pattern: /(^|\.)_?(client|httpClient|http)\.(GetAsync|PostAsync|PutAsync|PatchAsync|DeleteAsync|GetStringAsync|GetStreamAsync|GetByteArrayAsync)$/i, fixedOriginSafe: true }),
  sink("ssrf", CS, { pattern: /^(WebRequest\.Create|HttpWebRequest\.Create|WebClient\.DownloadString)$/, fixedOriginSafe: true }),
  sink("open-redirect", CS, { pattern: /^(Redirect|RedirectPermanent|Response\.Redirect|Results\.Redirect)$/, fixedOriginSafe: true }),
  sink("xss", CS, { pattern: /^(Html\.Raw|Response\.WriteAsync|Response\.Write)$/ }),
  sink("xss", CS, { pattern: /^(Content|Results\.Content)$/, when: /text\/html/ }),
  sink("code-injection", CS, { pattern: /^CSharpScript\.(EvaluateAsync|RunAsync|Create)$/ }),
  sink("deserialization", CS, { pattern: /^(new)?(BinaryFormatter|SoapFormatter|NetDataContractSerializer|LosFormatter|ObjectStateFormatter)\.Deserialize$/ }),
  // Rust: sqlx, diesel, postgres and rusqlite, std::process, std::fs, reqwest, axum and actix responses
  sink("sql-injection", RUST, { pattern: /^(sqlx\.)?(query|query_as|query_scalar)$|^(diesel\.)?sql_query$/ }),
  sink("sql-injection", RUST, { pattern: /\.(execute|batch_execute|query|query_one|query_opt|query_row|prepare|simple_query)$/ }),
  sink("command-injection", RUST, { pattern: /^((std\.)?process\.)?Command\.new$/ }),
  sink("command-injection", RUST, { pattern: /^((std\.)?process\.)?Command\.new(\.\w+)*\.(arg|args)$/, args: null, when: /Command::new\(\s*"([\w\/]*\/)?(sh|bash|zsh|cmd|cmd\.exe|powershell|pwsh)"/ }),
  sink("path-traversal", RUST, {
    pattern: /^((std|tokio|async_std)\.)?fs\.(read|read_to_string|read_dir|write|remove_file|remove_dir|remove_dir_all|create_dir_all|copy|rename|File\.open|File\.create)$|^File\.(open|create)$/,
  }),
  sink("ssrf", RUST, { pattern: /^reqwest\.(get|blocking\.get)$|(^|\.)(client|http_client)\.(get|post|put|patch|delete|request)$/, fixedOriginSafe: true }),
  sink("open-redirect", RUST, { pattern: /^Redirect\.(to|temporary|permanent|see_other)$/, fixedOriginSafe: true }),
  sink("xss", RUST, { pattern: /^(Html|response\.Html)$/ }),
  // Ruby: ActiveRecord, Kernel, Open3, File, Net::HTTP and HTTP gems, Rails
  sink("sql-injection", RB, {
    pattern: /(^|\.)(find_by_sql|count_by_sql|where|rewhere|order|reorder|group|having|joins|pluck|exists\?|from|lock|execute|exec_query|exec_update|exec_delete|select_all|select_one|select_value|select_values|select_rows|update_all|delete_all|delete_by)$/,
  }),
  sink("command-injection", RB, { pattern: /^((Kernel|Process)\.)?(system|exec|spawn)$|^Open3\.(capture2|capture2e|capture3|popen2|popen2e|popen3|pipeline\w*)$/, args: [], argv: { from: 0, spread: true } }),
  sink("command-injection", RB, { pattern: /^(`|IO\.popen|open|Kernel\.open)$/, args: null }),
  sink("code-injection", RB, { pattern: /(^|\.)(eval|instance_eval|class_eval|module_eval)$/ }),
  sink("path-traversal", RB, {
    pattern: /^(File|IO)\.(read|open|write|readlines|binread|binwrite|foreach|delete|unlink|new)$|^(send_file|open|FileUtils\.(rm|rm_f|rm_r|rm_rf|cp|mv|mkdir_p))$/,
  }),
  sink("ssrf", RB, { pattern: /^(Net\.HTTP\.(get|get_response|post_form)|URI\.open|(HTTParty|Faraday|RestClient|HTTP|Excon|Typhoeus)\.(get|post|put|patch|delete|head|request))$/, fixedOriginSafe: true }),
  sink("open-redirect", RB, { pattern: /^redirect_to$/, fixedOriginSafe: true }),
  sink("xss", RB, { pattern: /^raw$/ }),
  sink("deserialization", RB, { pattern: /^(Marshal\.(load|restore)|YAML\.unsafe_load|Psych\.unsafe_load|Oj\.load)$/ }),
  // PHP: mysqli, PDO, Laravel, shell functions and backticks, include, curl, Guzzle, output
  sink("sql-injection", PHP, { pattern: /^(mysqli_query|mysqli_real_query|mysqli_multi_query|mysql_query|pg_query|pg_send_query|sqlsrv_query|sqlite_query)$/, args: null }),
  sink("sql-injection", PHP, { pattern: /\.(query|exec|prepare|multi_query|real_query|whereRaw|orWhereRaw|havingRaw|orderByRaw|selectRaw|groupByRaw)$/ }),
  sink("sql-injection", PHP, { pattern: /^DB\.(select|statement|unprepared|raw|insert|update|delete)$/ }),
  sink("command-injection", PHP, { pattern: /^(exec|shell_exec|system|passthru|popen|proc_open|pcntl_exec)$/ }),
  sink("command-injection", PHP, { pattern: /^`$/, args: null }),
  sink("code-injection", PHP, { pattern: /^(eval|assert|create_function)$/ }),
  sink("path-traversal", PHP, { pattern: /^(include|include_once|require|require_once)$/, args: null }),
  sink("path-traversal", PHP, {
    pattern: /^(file_get_contents|file_put_contents|fopen|readfile|file|unlink|opendir|scandir|copy|rename|mkdir|rmdir|parse_ini_file|highlight_file|show_source)$/,
  }),
  sink("ssrf", PHP, { pattern: /^curl_init$|^Http\.(get|post|put|patch|delete)$|(^|\.)\$(client|http|guzzle|httpClient)\.(get|post|put|patch|delete|request)$/i, fixedOriginSafe: true }),
  sink("open-redirect", PHP, { pattern: /^header$/, when: /^header\s*\(\s*["']location\s*:/i }),
  sink("open-redirect", PHP, { pattern: /^(redirect|redirect\.(to|away)|Redirect\.(to|away))$/, fixedOriginSafe: true }),
  sink("xss", PHP, { pattern: /^(echo|print|printf|vprintf)$/, args: null }),
  sink("deserialization", PHP, { pattern: /^unserialize$/ }),
  // Swift: SQLite and Vapor's SQL, Foundation processes and files, URLSession, Vapor redirects
  sink("sql-injection", SWIFT, { pattern: /(^|\.)(sqlite3_exec|sqlite3_prepare|sqlite3_prepare_v2|sqlite3_prepare_v3)$/, args: [1] }),
  sink("sql-injection", SWIFT, { pattern: /(^|\.)(db|database|sql|conn|connection)\.(raw|execute|query|run|prepare)$/i }),
  sink("sql-injection", SWIFT, { pattern: /^SQLQueryString$/ }),
  sink("command-injection", SWIFT, { pattern: /^(system|popen)$/ }),
  sink("command-injection", SWIFT, { pattern: /^(Process\.launchedProcess|NSTask\.launchedTask)$/, args: [], argv: { from: 0, spread: true } }),
  sink("path-traversal", SWIFT, { pattern: /^FileManager\.default\.(contents|createFile|removeItem|copyItem|moveItem|contentsOfDirectory|createDirectory)$|(^|\.)fileio\.(streamFile|readFile|collectFile)$/i, args: null }),
  sink("path-traversal", SWIFT, { pattern: /^(String|Data|FileHandle|NSData|NSString)$/, args: null, when: /\(\s*(contentsOfFile|forReadingAtPath|forWritingAtPath|forUpdatingAtPath)\s*:/ }),
  sink("ssrf", SWIFT, { pattern: /^(URL|URLRequest)$/, fixedOriginSafe: true, unless: /fileURLWithPath/ }),
  sink("ssrf", SWIFT, { pattern: /(^|\.)client\.(get|post|put|patch|delete|send)$/, fixedOriginSafe: true }),
  sink("open-redirect", SWIFT, { pattern: /(^|\.)(req\.)?redirect$/, args: null, fixedOriginSafe: true }),
  // Scala: JDBC as in Java, Anorm and Slick plain SQL, scala.sys.process, files, Play responses
  sink("sql-injection", SCALA, { pattern: /(^|\.)(executeQuery|executeUpdate|executeLargeUpdate|execute|prepareStatement|prepareCall|addBatch|createQuery|createNativeQuery)$/ }),
  sink("sql-injection", SCALA, { pattern: /^(SQL|sql\.Statement|sqlu|sql)$|(^|\.)jdbcTemplate\.(update|query|queryForObject|queryForList|queryForMap|batchUpdate)$/i }),
  // cmd.! and cmd.!! run the command their receiver builds (a string, Seq(...) or Process(...))
  sink("command-injection", SCALA, { pattern: /^!!?$/, args: null }),
  sink("command-injection", SCALA, { pattern: /^Runtime\.getRuntime\.exec$/, args: [1], argv: { from: 0, spread: false } }),
  sink("command-injection", SCALA, { pattern: /^ProcessBuilder$/, args: [], argv: { from: 0, spread: true } }),
  sink("path-traversal", SCALA, { pattern: /^(File|FileInputStream|FileReader|FileOutputStream|Paths\.get|Path\.of|Source\.fromFile|scala\.io\.Source\.fromFile|os\.read|os\.write|os\.remove)$/, args: null }),
  sink("path-traversal", SCALA, { pattern: /^(Ok|Results\.Ok)\.sendFile$/, args: null }),
  sink("ssrf", SCALA, { pattern: /^(URL|Source\.fromURL|scala\.io\.Source\.fromURL|ws\.url|wsClient\.url|Uri)$/, fixedOriginSafe: true }),
  sink("open-redirect", SCALA, { pattern: /^(Redirect|Results\.Redirect|redirect)$/, fixedOriginSafe: true }),
  sink("xss", SCALA, { pattern: /^(Html|play\.twirl\.api\.Html)$/ }),
  sink("xss", SCALA, { pattern: /^(Ok|Results\.Ok)$/, when: /\.as\(\s*(HTML|"text\/html)/ }),
  // Dart: sqflite and sqlite3, dart:io processes and files, http, shelf
  sink("sql-injection", DART, { pattern: /(^|\.)(rawQuery|rawInsert|rawUpdate|rawDelete|execute|select|prepare)$/ }),
  sink("command-injection", DART, { pattern: /^Process\.(run|runSync|start)$/, args: [], argv: { from: 0, spread: true } }),
  sink("path-traversal", DART, { pattern: /^(File|Directory|Link|File\.fromUri)$/, args: null }),
  sink("ssrf", DART, { pattern: /^(http\.(get|post|put|patch|delete|head|read|readBytes)|Uri\.parse|HttpClient\.(getUrl|postUrl|openUrl)|(client|httpClient|dio)\.(get|post|put|patch|delete|getUrl|postUrl|openUrl))$/, fixedOriginSafe: true }),
  sink("open-redirect", DART, { pattern: /^(Response\.(found|movedPermanently|seeOther)|(request\.)?response\.redirect)$/, fixedOriginSafe: true }),
  // C and C++: libc processes and files, SQLite, MySQL and PostgreSQL clients, formatted output
  sink("command-injection", C, { pattern: /^(std\.)?(system|popen|_popen|_wsystem|wordexp)$/ }),
  sink("command-injection", C, { pattern: /^(execl|execlp|execle|execv|execvp|execvpe|posix_spawn|posix_spawnp)$/, args: [], argv: { from: 0, spread: true } }),
  sink("sql-injection", C, { pattern: /^(sqlite3_exec|sqlite3_prepare|sqlite3_prepare_v2|sqlite3_prepare_v3|sqlite3_prepare16|mysql_query|mysql_real_query|PQexec|PQsendQuery)$/, args: [1] }),
  // libpqxx transactions, MySQL Connector/C++ and SQLiteCpp statements
  sink("sql-injection", CPP, { pattern: /\.(exec|exec0|exec1|exec_params|execute|executeQuery|executeUpdate)$/ }),
  sink("path-traversal", C, { pattern: /^(std\.)?(fopen|freopen|open|openat|creat|unlink|remove|rename|opendir|mkdir|rmdir|truncate|chmod|chown|access|stat|lstat)$/ }),
  sink("path-traversal", CPP, { pattern: /^((std\.)?(ifstream|ofstream|fstream)|(std\.)?filesystem\.(remove|remove_all|copy|copy_file|rename|create_directory|create_directories))$/, args: null }),
  sink("ssrf", C, { pattern: /^curl_easy_setopt$/, args: [2], when: /CURLOPT_URL/ }),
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
  // an ORM lookup returns stored records the arguments only select (Share.findOne({ where: { id } })), not the
  // input; a function of the project reached by a relative import (module "") is analyzed instead
  clean(TS, ALL, {
    module: /./,
    member: /^(findOne|findOneBy|findOneOrFail|findOneByOrFail|findByPk|findById|findAll|findAndCountAll|findUnique|findUniqueOrThrow|findFirst|findFirstOrThrow|findMany)$/,
  }),
  clean(PY, ALL, { pattern: /^(int|float|bool|len|uuid\.UUID)$/ }),
  clean(PY, ["path-traversal"], { pattern: /^(os\.path\.basename|secure_filename|werkzeug\.utils\.secure_filename)$/ }),
  clean(PY, ["command-injection"], { pattern: /^(shlex\.quote|pipes\.quote)$/ }),
  clean(PY, ["xss"], { pattern: /^(escape|html\.escape|markupsafe\.escape|bleach\.clean)$/ }),
  // Django URL reversal builds a path of this app from a route name: never another origin
  clean(PY, ["open-redirect", "ssrf"], { pattern: /^(reverse|reverse_lazy|resolve_url|urls\.reverse|django\.urls\.reverse)$/ }),
  clean(GO, ALL, { pattern: /^strconv\.(Atoi|ParseInt|ParseUint|ParseFloat|ParseBool)$/ }),
  clean(GO, ["path-traversal"], { pattern: /^(filepath|path)\.Base$/ }),
  clean(GO, ["xss", "open-redirect"], { pattern: /^(html\.EscapeString|url\.QueryEscape|url\.PathEscape|template\.HTMLEscapeString)$/ }),
  clean(JVM, ALL, { pattern: /^(Integer\.(parseInt|valueOf)|Long\.(parseLong|valueOf)|UUID\.fromString|Boolean\.parseBoolean)$/ }),
  clean(JVM, ["path-traversal"], { pattern: /^FilenameUtils\.getName$/ }),
  clean(JVM, ["xss"], { pattern: /^(StringEscapeUtils\.escapeHtml4?|HtmlUtils\.htmlEscape|Encode\.forHtml\w*|ESAPI\.encoder\.encodeForHTML(Attribute)?)$/ }),
  clean(KT, ALL, { member: /^(toInt|toIntOrNull|toLong|toLongOrNull|toShort|toDouble|toDoubleOrNull|toFloat|toBoolean|toBooleanStrict)$/ }),
  clean(CS, ALL, { pattern: /^((int|long|short|decimal|double|float|bool|Guid|Int32|Int64|Int16|Decimal|Double|Boolean)\.(Parse|TryParse)|Convert\.To(Int16|Int32|Int64|Decimal|Double|Boolean))$/ }),
  clean(CS, ["xss"], { pattern: /^(HtmlEncoder\.Default\.Encode|WebUtility\.HtmlEncode|HttpUtility\.HtmlEncode|System\.Net\.WebUtility\.HtmlEncode)$/ }),
  clean(CS, ["path-traversal"], { pattern: /^Path\.GetFileName$/ }),
  clean(RUST, ALL, { member: /^parse$/ }),
  clean(RUST, ["xss"], { pattern: /^(html_escape\.encode_\w+|ammonia\.clean|askama_escape\.escape|v_htmlescape\.escape)$/ }),
  clean(RUST, ["command-injection"], { pattern: /^(shell_escape\.escape|shlex\.(quote|try_quote))$/ }),
  clean(RB, ALL, { member: /^(to_i|to_f|to_r|to_c)$/ }),
  clean(RB, ALL, { pattern: /^(Integer|Float)$/ }),
  clean(RB, ["command-injection"], { pattern: /^(Shellwords\.(escape|shellescape)|\w+\.shellescape)$/ }),
  clean(RB, ["xss"], { pattern: /^(h|html_escape|ERB\.Util\.(h|html_escape)|CGI\.escapeHTML|sanitize|Rack\.Utils\.escape_html)$/ }),
  clean(RB, ["path-traversal"], { pattern: /^File\.basename$/ }),
  clean(RB, ["sql-injection"], { pattern: /(^|\.)(quote|sanitize_sql\w*)$/ }),
  clean(PHP, ALL, { pattern: /^(intval|floatval|boolval|abs|count)$/ }),
  clean(PHP, ["xss"], { pattern: /^(htmlspecialchars|htmlentities|strip_tags|e|esc_html|esc_attr)$/ }),
  clean(PHP, ["command-injection"], { pattern: /^(escapeshellarg|escapeshellcmd)$/ }),
  clean(PHP, ["path-traversal"], { pattern: /^basename$/ }),
  clean(PHP, ["sql-injection"], { pattern: /^(mysqli_real_escape_string|mysql_real_escape_string|pg_escape_string|pg_escape_literal|addslashes)$|\.(quote|real_escape_string|escape_string)$/ }),
  clean(SWIFT, ALL, { pattern: /^(Int|Int8|Int16|Int32|Int64|UInt|UInt8|UInt16|UInt32|UInt64|Double|Float|Bool|UUID|Decimal)$/ }),
  clean(SWIFT, ["path-traversal"], { member: /^lastPathComponent$/ }),
  clean(SWIFT, ["xss", "open-redirect"], { member: /^addingPercentEncoding$/ }),
  clean(SCALA, ALL, { member: /^(toInt|toIntOption|toLong|toLongOption|toShort|toDouble|toDoubleOption|toFloat|toBoolean|toBooleanOption)$/ }),
  clean(SCALA, ["xss"], { pattern: /^(HtmlFormat\.escape|StringEscapeUtils\.escapeHtml4?)$/ }),
  clean(DART, ALL, { pattern: /^(int|double|num|bool|BigInt|Uuid)\.(parse|tryParse)$/ }),
  clean(DART, ["path-traversal"], { pattern: /^(p|path)\.basename$|^basename$/ }),
  clean(DART, ["xss", "open-redirect"], { pattern: /^(htmlEscape\.convert|HtmlEscape\.convert|Uri\.encodeComponent|Uri\.encodeQueryComponent)$/ }),
  clean(C, ALL, { pattern: /^(std\.)?(atoi|atol|atoll|atof|strtol|strtoll|strtoul|strtoull|strtod|strtof|stoi|stol|stoll|stoul|stoull|stod|stof)$/ }),
  clean(C, ["sql-injection"], { pattern: /^(sqlite3_mprintf|sqlite3_snprintf|mysql_real_escape_string|PQescapeLiteral|PQescapeStringConn)$/ }),
  clean(C, ["path-traversal"], { pattern: /^(basename|realpath|(std\.)?filesystem\.path\.filename)$/ }),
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
