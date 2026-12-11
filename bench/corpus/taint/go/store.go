package main

import "database/sql"

func findUser(db *sql.DB, name string) (*sql.Rows, error) {
	return runQuery(db, userQuery(name))
}

func userQuery(name string) string {
	return "SELECT id, email FROM users WHERE name = '" + name + "'"
}

func runQuery(db *sql.DB, query string) (*sql.Rows, error) {
	return db.Query(query)
}

func findUserSafe(db *sql.DB, name string) (*sql.Rows, error) {
	return runParamQuery(db, "SELECT id, email FROM users WHERE name = $1", name)
}

func runParamQuery(db *sql.DB, query string, args ...any) (*sql.Rows, error) {
	return db.Query(query, args...)
}
