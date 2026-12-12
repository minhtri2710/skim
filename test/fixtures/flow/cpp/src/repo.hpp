#pragma once
#include <string>
#include <sqlite3.h>

class Repo {
public:
    void find(const std::string &name) {
        std::string sql = "SELECT * FROM users WHERE name = '" + name + "'";
        sqlite3_exec(db_, sql.c_str(), nullptr, nullptr, nullptr);
    }

    void count(int id) {
        std::string sql = "SELECT count(*) FROM orders WHERE user_id = " + std::to_string(id);
        sqlite3_exec(db_, sql.c_str(), nullptr, nullptr, nullptr);
    }

private:
    sqlite3 *db_ = nullptr;
};
