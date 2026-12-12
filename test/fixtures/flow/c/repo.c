#include <stdio.h>
#include <sqlite3.h>
#include "repo.h"

extern sqlite3 *db;

void repo_find(const char *name) {
    char sql[256];
    snprintf(sql, sizeof(sql), "SELECT * FROM users WHERE name = '%s'", name);
    sqlite3_exec(db, sql, NULL, NULL, NULL);
}

void repo_count(int id) {
    char sql[256];
    snprintf(sql, sizeof(sql), "SELECT count(*) FROM orders WHERE user_id = %d", id);
    sqlite3_exec(db, sql, NULL, NULL, NULL);
}
