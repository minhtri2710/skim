def execute_raw(q):
    return db.cursor().execute("SELECT * FROM t WHERE q = '" + q + "'")
