package shop

import java.sql.Connection

class UserRepo(private val conn: Connection) {
    fun find(name: String): String {
        val sql = "SELECT * FROM users WHERE name = '$name'"
        conn.createStatement().executeQuery(sql)
        return sql
    }

    fun count(id: Int) {
        conn.createStatement().executeQuery("SELECT count(*) FROM orders WHERE user_id = " + id)
    }
}
