import SQLite3

final class UserRepo {
    let db: OpaquePointer?

    init(db: OpaquePointer?) {
        self.db = db
    }

    func find(_ name: String) -> String {
        let sql = "SELECT * FROM users WHERE name = '\(name)'"
        sqlite3_exec(db, sql, nil, nil, nil)
        return sql
    }

    func count(_ id: Int) {
        let sql = "SELECT count(*) FROM orders WHERE user_id = \(id)"
        sqlite3_exec(db, sql, nil, nil, nil)
    }
}
