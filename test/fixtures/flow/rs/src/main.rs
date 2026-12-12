use axum::extract::Query;

struct Repo {}

impl Repo {
    fn find(&self, name: &str) -> String {
        let sql = format!("SELECT * FROM users WHERE name = '{name}'");
        sqlx::query(&sql);
        sql
    }

    fn count(&self, id: i64) {
        let sql = format!("SELECT count(*) FROM orders WHERE user_id = {}", id);
        sqlx::query(&sql);
    }
}

fn users(Query(params): Query<Params>, repo: Repo) -> String {
    let name = params.name;
    if name.is_empty() {
        return String::new();
    }
    let id: i64 = params.id.parse().unwrap();
    repo.count(id);
    repo.find(&name)
}
