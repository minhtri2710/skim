import sqlite3

conn = sqlite3.connect("app.db")

def find_user(name):
    cursor = conn.cursor()
    query = f"SELECT * FROM users WHERE name = '{name}'"
    cursor.execute(query)
    return cursor.fetchall()

def count_users(limit):
    cursor = conn.cursor()
    cursor.execute(f"SELECT count(*) FROM users LIMIT {limit}")
    return cursor.fetchone()
