package shop

import java.sql.Connection

class UserRepo(conn: Connection) {
  def find(name: String): String = {
    val sql = s"SELECT * FROM users WHERE name = '$name'"
    conn.createStatement().executeQuery(sql)
    sql
  }

  def count(id: Int): Unit = {
    conn.createStatement().executeQuery("SELECT count(*) FROM orders WHERE user_id = " + id)
  }
}
