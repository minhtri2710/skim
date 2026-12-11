def find_user(conn, name):
    return _run(conn, _user_query(name))


def _user_query(name):
    return f"SELECT id, email FROM users WHERE name = '{name}'"


def _run(conn, sql):
    return conn.execute(sql).fetchall()


def find_user_safe(conn, name):
    return _run_params(conn, "SELECT id, email FROM users WHERE name = ?", (name,))


def _run_params(conn, sql, params):
    return conn.execute(sql, params).fetchall()
