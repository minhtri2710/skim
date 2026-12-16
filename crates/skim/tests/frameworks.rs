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
