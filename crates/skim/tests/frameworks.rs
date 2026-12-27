//! Built-in route and side-effect catalogs of Rails, Laravel, ASP.NET, axum, actix-web and Ktor, each with the lookalike it
//! must not match.

mod support;

use std::path::Path;

use skim::tmpdir::TmpDir;
use support::skim;

fn project(label: &str, files: &[(&str, &str)]) -> TmpDir {
    let root = TmpDir::canonical(label);
    for (path, text) in files {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    root
}

fn out(root: &Path, args: &[&str]) -> String {
    let run = skim(root, args);
    assert_eq!(run.code, 0, "{args:?}: {}", run.stderr);
    run.stdout
}

const FILES: &[(&str, &str)] = &[
    (
        "rb/config/routes.rb",
        "Rails.application.routes.draw do\n  get '/users', to: 'users#index'\n  post '/users', to: 'users#create'\n  delete '/users/:id', to: 'users#destroy'\nend\n",
    ),
    (
        "rb/app/user_service.rb",
        "class UserService\n  def save(attrs)\n    User.create(attrs)\n  end\n  def find(id)\n    User.find(id)\n  end\n  def drop(user)\n    user.destroy\n  end\n  def enqueue(id)\n    WelcomeWorker.perform_async(id)\n  end\n  def plain(h)\n    h.get('x')\n  end\n  def files\n    File.delete('x')\n  end\nend\n",
    ),
    (
        "php/routes/web.php",
        "<?php\nuse Illuminate\\Support\\Facades\\Route;\nuse Illuminate\\Support\\Facades\\DB;\nRoute::get('/users', [UserController::class, 'index']);\nRoute::post('/users', 'UserController@store');\nfunction rows() { return DB::select('select * from users'); }\nfunction add() { DB::insert('insert into users (a) values (?)', [1]); }\nfunction other($r) { return $r->get('x'); }\n",
    ),
    (
        "php/app/Svc.php",
        "<?php\nuse Illuminate\\Database\\Eloquent\\Model;\nclass Svc { function mk($a) { return User::create($a); } function d($u) { $u->delete(); } }\n",
    ),
    (
        "cs/Ctl.cs",
        "using Microsoft.AspNetCore.Mvc;\nusing Microsoft.EntityFrameworkCore;\nusing System.Net.Http;\n[Route(\"api/users\")]\npublic class UsersController : ControllerBase {\n  private readonly DbContext db; private readonly HttpClient http;\n  [HttpGet(\"{id}\")]\n  public object Get(int id) { return null; }\n  [HttpPost]\n  public async Task Create() { await db.SaveChangesAsync(); await http.GetAsync(\"http://x/y\"); }\n  public void Plain() { }\n}\npublic static class Eps { public static void Map(WebApplication app) { app.MapGet(\"/ping\", () => \"x\"); app.MapPost(\"/p\", () => \"y\"); } }\n",
    ),
    (
        "cs/Other.cs",
        "public class Other {\n  [HttpGet(\"/nope\")]\n  public void NotAspNet() { }\n}\n",
    ),
    (
        "rs/src/main.rs",
        "use axum::{Router, routing::get};\nuse actix_web::{get, post, web};\n#[get(\"/hello\")]\nasync fn hello() -> String { String::new() }\n#[post(\"/items\")]\nasync fn items() {}\n#[derive(Debug)]\nstruct S;\nfn app() -> Router { Router::new().route(\"/a\", get(handler_a).post(handler_b)) }\nasync fn handler_a() {}\nasync fn handler_b() {}\nasync fn call() { reqwest::get(\"http://x\").await; }\nasync fn q(pool: &sqlx::PgPool) { sqlx::query(\"insert into t values (1)\").execute(pool).await; }\n",
    ),
    (
        "rs/src/plain.rs",
        "#[get(\"/not-actix\")]\nfn nope() {}\nfn q(m: std::collections::HashMap<String, String>) { m.get(\"x\"); }\n",
    ),
    (
        "kt/src/App.kt",
        "import io.ktor.server.routing.*\nimport org.jetbrains.exposed.sql.*\nfun Application.module() {\n  routing {\n    get(\"/users\") { call.respond(\"x\") }\n    post(\"/users\") { call.respond(\"y\") }\n  }\n}\nfun w() { Users.insert { it[name] = \"a\" } }\n",
    ),
    (
        "kt/src/Plain.kt",
        "fun other(m: Map<String,String>) { m.get(\"x\") }\nfun mapped() { get(\"/not-ktor\") { } }\n",
    ),
];

fn indexed(label: &str) -> (TmpDir, String) {
    let root = project(label, FILES);
    out(&root, &["index", "."]);
    let overview = out(&root, &["overview"]);
    (root, overview)
}

fn effects(root: &Path) -> String {
    let db = root.join(".skim/skim.db");
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn
        .prepare("select symbol_id || '|' || kind || '|' || operation || '|' || target from effects order by 1")
        .unwrap();
    stmt.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn framework_routes_become_entry_points_and_lookalikes_do_not() {
    let (_root, overview) = indexed("frameworks-routes");
    let routes: Vec<&str> = overview
        .lines()
        .filter(|l| l.starts_with("http "))
        .collect();
    let want = [
        "http GET /ping  -> cs/Ctl.cs:Eps.Map",
        "http POST /p  -> cs/Ctl.cs:Eps.Map",
        "http POST /api/users  -> cs/Ctl.cs:UsersController.Create",
        "http GET /api/users/{id}  -> cs/Ctl.cs:UsersController.Get",
        "http GET /users  -> kt/src/App.kt:module",
        "http POST /users  -> kt/src/App.kt:module",
        "http GET /users  -> php/routes/web.php:<module>",
        "http POST /users  -> php/routes/web.php:<module>",
        "http DELETE /users/:id  -> rb/config/routes.rb:<module>",
        "http GET /users  -> rb/config/routes.rb:<module>",
        "http POST /users  -> rb/config/routes.rb:<module>",
        "http GET /a  -> rs/src/main.rs:app",
        "http POST /a  -> rs/src/main.rs:app",
        "http GET /hello  -> rs/src/main.rs:hello",
        "http POST /items  -> rs/src/main.rs:items",
    ];
    let mut got: Vec<&str> = routes.clone();
    got.sort();
    let mut want: Vec<&str> = want.to_vec();
    want.sort();
    assert_eq!(got, want, "{overview}");
    for lookalike in ["/nope", "/not-actix", "/not-ktor"] {
        assert!(
            !overview.contains(lookalike),
            "{lookalike} matched:\n{overview}"
        );
    }
}

#[test]
fn framework_calls_become_effects_and_lookalikes_do_not() {
    let (root, _) = indexed("frameworks-effects");
    let got = effects(&root);
    let want = [
        "cs/Ctl.cs#UsersController.Create|db-write|save|db",
        "cs/Ctl.cs#UsersController.Create|http-out|get|http://x/y",
        "kt/src/App.kt#w|db-write|insert|Users",
        "php/app/Svc.php#Svc.d|db-write|delete|$u",
        "php/app/Svc.php#Svc.mk|db-write|insert|User",
        "php/routes/web.php#add|db-write|insert|users",
        "php/routes/web.php#rows|db-read|select|users",
        "rb/app/user_service.rb#UserService.drop|db-write|delete|user",
        "rb/app/user_service.rb#UserService.enqueue|queue-publish|publish|sidekiq:WelcomeWorker",
        "rb/app/user_service.rb#UserService.find|db-read|select|User",
        "rb/app/user_service.rb#UserService.save|db-write|insert|User",
        "rs/src/main.rs#call|http-out|get|http://x",
        "rs/src/main.rs#q|db-write|insert|t",
    ]
    .join("\n");
    assert_eq!(got, want);
}

#[test]
fn go_file_writes_and_subprocesses_are_effects_by_their_package_and_lookalike_methods_are_not() {
    let root = project(
        "go-effects",
        &[
            ("go.mod", "module ex.com/app\n\ngo 1.22\n"),
            (
                "app/a.go",
                "package app\n\nimport (\n\t\"os\"\n\t\"os/exec\"\n\tfsx \"os\"\n\tex \"os/exec\"\n\t\"ex.com/app/lib\"\n)\n\ntype runner struct{}\n\nfunc (runner) Command(a string)   {}\nfunc (runner) WriteFile(a string) {}\n\nfunc Writes()    { os.WriteFile(\"x\", nil, 0o644) }\nfunc Aliased()   { fsx.Remove(\"y\") }\nfunc Spawns()    { exec.Command(\"ls\").Run() }\nfunc Aliased2()  { ex.Command(\"pwd\").Output() }\nfunc Local()     { c := exec.Command(\"git\"); c.Start() }\nfunc Combined()  { exec.CommandContext(nil, \"make\").CombinedOutput() }\nfunc Ctx()       { exec.CommandContext(nil, \"git\") }\nfunc Built()     { c := exec.Command(\"rm\"); _ = c }\nfunc Wrapped()   { lib.Save(\"z\") }\nfunc Lookalike() { r := runner{}; r.Command(\"a\"); r.WriteFile(\"b\") }\nfunc Reads()     { os.ReadFile(\"x\") }\nfunc ReadOnly()  { os.OpenFile(\"x\", os.O_RDONLY, 0) }\nfunc Plain()     { os.OpenFile(\"x\", os.O_WRONLY, 0o644) }\nfunc Appends()   { os.OpenFile(\"x\", os.O_APPEND|os.O_WRONLY, 0o644) }\nfunc Creates()   { os.OpenFile(\"x\", os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o644) }\nfunc Moves()     { os.Rename(\"src\", \"dst\"); os.Symlink(\"t\", \"lnk\") }\n\n",
            ),
            (
                "lib/l.go",
                "package lib\n\nimport \"os\"\n\nfunc Save(p string) error { return os.WriteFile(p, nil, 0o600) }\n",
            ),
            (
                "own/o.go",
                "package own\n\nfunc WriteFile(p string) {}\nfunc Command(p string) {}\nfunc Use() { WriteFile(\"a\"); Command(\"b\") }\n",
            ),
        ],
    );
    out(&root, &["index", "."]);
    let want = [
        "app/a.go#Aliased2|process|exec|pwd",
        "app/a.go#Aliased|fs-write|delete|y",
        "app/a.go#Appends|fs-write|append|x",
        "app/a.go#Combined|process|exec|make",
        "app/a.go#Creates|fs-write|create|x",
        "app/a.go#Local|process|exec|?",
        "app/a.go#Moves|fs-write|create|lnk",
        "app/a.go#Moves|fs-write|move|dst",
        "app/a.go#Spawns|process|exec|ls",
        "app/a.go#Writes|fs-write|put|x",
        "lib/l.go#Save|fs-write|put|p",
    ]
    .join("\n");
    assert_eq!(effects(&root), want);
}

#[test]
fn python_mail_and_network_calls_are_effects_by_their_module_and_lookalikes_are_not() {
    let root = project(
        "py-net-effects",
        &[
            ("pyproject.toml", "[project]\nname = \"p\"\n"),
            ("app/__init__.py", ""),
            (
                "app/net.py",
                "import smtplib\nimport smtplib as mailer\nimport http.client\nfrom urllib.request import urlopen\n\n\ndef mail(to):\n    s = smtplib.SMTP(\"localhost\")\n    s.sendmail(\"a@x.invalid\", [to], \"b\")\n\n\ndef aliased(msg):\n    with mailer.SMTP_SSL(\"h\") as s:\n        s.send_message(msg)\n\n\ndef get():\n    return urlopen(\"https://a.invalid/x\")\n\n\ndef post():\n    return urlopen(\"https://a.invalid/y\", b\"d\")\n\n\ndef unset():\n    return urlopen(\"https://a.invalid/u\", data=None)\n\n\ndef maybe(body):\n    return urlopen(\"https://a.invalid/m\", body)\n\n\ndef client():\n    c = http.client.HTTPSConnection(\"api.invalid\")\n    c.request(\"PUT\", \"/v1/items\")\n\n\nclass Fake:\n    def sendmail(self, a, b, c):\n        return None\n\n\ndef lookalike(to):\n    f = Fake()\n    f.sendmail(\"a\", [to], \"b\")\n\n\ndef shadowed(smtplib, to):\n    smtplib.SMTP(\"x\").sendmail(\"a\", [to], \"b\")\n",
            ),
            (
                "app/own.py",
                "def urlopen(u):\n    return u\n\n\ndef local():\n    return urlopen(\"https://b.invalid/z\")\n",
            ),
        ],
    );
    out(&root, &["index", "."]);
    let want = [
        "app/net.py#aliased|mail-send|send|?",
        "app/net.py#client|http-out|put|/v1/items",
        "app/net.py#get|http-out|get|https://a.invalid/x",
        "app/net.py#mail|mail-send|send|[to]",
        "app/net.py#maybe|http-out|request|https://a.invalid/m",
        "app/net.py#post|http-out|post|https://a.invalid/y",
        "app/net.py#unset|http-out|get|https://a.invalid/u",
    ]
    .join("\n");
    assert_eq!(effects(&root), want);
}

/// A forward slice reports an effect several calls away, and never claims that none is reachable while a call on
/// the way is unresolved or the depth limit cuts the walk short.
#[test]
fn a_forward_slice_reaches_effects_through_calls_and_names_what_it_could_not_follow() {
    let root = project(
        "py-forward",
        &[
            ("pyproject.toml", "[project]\nname = \"p\"\n"),
            ("app/__init__.py", ""),
            (
                "app/mail.py",
                "import smtplib\n\n\ndef send(to):\n    smtplib.SMTP(\"h\").sendmail(\"a\", [to], \"b\")\n",
            ),
            (
                "app/flow.py",
                "from app.mail import send\n\n\ndef notify(to):\n    if to:\n        send(to)\n\n\ndef top(to):\n    notify(to)\n\n\ndef ping(n):\n    pong(n)\n\n\ndef pong(n):\n    ping(n)\n",
            ),
            (
                "src/o.ts",
                "export function opaque(to: string) {\n  missingHelper(to);\n}\n",
            ),
        ],
    );
    out(&root, &["index", "."]);
    let top = out(
        &root,
        &["slice", "app/flow.py:top", "--forward", "--effects"],
    );
    assert!(
        top.contains("effect: mail-send send [to] at app/mail.py:5"),
        "{top}"
    );
    assert!(top.contains("## app/flow.py:notify"), "{top}");
    assert!(!top.contains("no indexed side effect"), "{top}");
    let cut = out(
        &root,
        &["slice", "app/flow.py:top", "--forward", "--depth", "1"],
    );
    assert!(
        cut.contains("the walk stopped at depth 1 with calls left"),
        "{cut}"
    );
    assert!(!cut.contains("no indexed side effect"), "{cut}");
    let cycle = out(&root, &["slice", "app/flow.py:ping", "--forward"]);
    assert!(
        cycle.contains("no indexed side effect is reachable"),
        "{cycle}"
    );
    assert!(!cycle.contains("the walk stopped"), "{cycle}");
    let opaque = out(&root, &["slice", "src/o.ts:opaque", "--forward"]);
    assert!(
        opaque.contains(
            "1 call on the way not resolved, which may perform effects: src/o.ts:2 missingHelper"
        ),
        "{opaque}"
    );
    assert!(!opaque.contains("no indexed side effect"), "{opaque}");
}

/// A global fetch is an effect through the default library TypeScript loads when no target is set, with no ambient
/// types installed; a local function named fetch is not.
#[test]
fn a_global_fetch_without_installed_types_is_an_effect_and_a_local_fetch_is_not() {
    let root = project(
        "ts-fetch",
        &[
            ("package.json", "{\"name\":\"t\",\"private\":true}"),
            ("tsconfig.json", "{\"compilerOptions\":{\"strict\":true}}"),
            (
                "src/a.ts",
                "export async function send(to: string) {\n  await fetch(\"https://mail.invalid/send\", { method: \"POST\", body: to });\n}\n",
            ),
            (
                "src/b.ts",
                "function fetch(u: string) { return u; }\nexport function local() { return fetch(\"https://x.invalid\"); }\n",
            ),
        ],
    );
    out(&root, &["index", "."]);
    assert_eq!(
        effects(&root),
        "src/a.ts#send|http-out|post|https://mail.invalid/send"
    );
}

/// An explicit lib list or noLib decides the libraries, never the embedded default: fetch is declared only by the dom
/// library, and nothing is declared without libraries.
#[test]
fn explicit_lib_and_nolib_choose_the_libraries_instead_of_the_default_one() {
    let source = "export async function go() {\n  await fetch(\"https://a.invalid/x\", { method: \"POST\" });\n  throw new Error(\"x\");\n}\n";
    let cases = [
        (
            r#"{"compilerOptions":{"lib":["es5"]}}"#,
            "",
            "ext:global#Error unresolved:fetch",
        ),
        (
            r#"{"compilerOptions":{"lib":["es5","dom"]}}"#,
            "src/a.ts#go|http-out|post|https://a.invalid/x",
            "ext:global#Error ext:global#fetch",
        ),
        (
            r#"{"compilerOptions":{"noLib":true}}"#,
            "",
            "unresolved:Error unresolved:fetch",
        ),
    ];
    for (tsconfig, want_effects, want_callees) in cases {
        let root = project(
            "ts-libs",
            &[
                ("package.json", "{\"name\":\"t\",\"private\":true}"),
                ("tsconfig.json", tsconfig),
                ("src/a.ts", source),
            ],
        );
        out(&root, &["index", "."]);
        assert_eq!(effects(&root), want_effects, "{tsconfig}");
        let conn = rusqlite::Connection::open(root.join(".skim/skim.db")).unwrap();
        let callees: Vec<String> = conn
            .prepare("select to_id from edges where from_id = 'src/a.ts#go' order by 1")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(callees.join(" "), want_callees, "{tsconfig}");
    }
}

#[test]
fn go_http_requests_are_sent_by_the_package_or_a_client() {
    let root = project(
        "frameworks-go-http",
        &[
            ("go.mod", "module example.com/app\ngo 1.21\n"),
            (
                "app.go",
                "package app\n\nimport \"net/http\"\n\ntype api struct{ hc *http.Client }\n\ntype wrapped struct{ *http.Client }\n\nfunc fetch() { http.Get(\"http://a\") }\nfunc direct(c *http.Client) { c.Head(\"http://b\") }\nfunc (a *api) field() { a.hc.Post(\"http://c\", \"\", nil) }\nfunc shared() { http.DefaultClient.Get(\"http://d\") }\nfunc embedded(w wrapped) { w.PostForm(\"http://e\", nil) }\nfunc handler(w http.ResponseWriter, r *http.Request) {\n\tr.Header.Get(\"X-A\")\n\tw.Header().Get(\"X-B\")\n\tr.URL.Query().Get(\"q\")\n}\nfunc header(h http.Header) { h.Get(\"X-C\") }\nfunc response(c *http.Client, r *http.Request) {\n\tres, _ := c.Do(r)\n\tres.Header.Get(\"X-D\")\n}\n",
            ),
        ],
    );
    out(&root, &["index"]);
    assert_eq!(
        effects(&root),
        [
            "app.go#api.field|http-out|post|http://c",
            "app.go#direct|http-out|head|http://b",
            "app.go#embedded|http-out|post|http://e",
            "app.go#fetch|http-out|get|http://a",
            "app.go#shared|http-out|get|http://d",
        ]
        .join("\n")
    );
}
