#include <cstdlib>
#include <string>
#include "repo.hpp"

class Server {
public:
    explicit Server(Repo &repo) : repo_(repo) {}

    void handle() {
        const char *raw = std::getenv("USER_NAME");
        if (raw == nullptr) {
            return;
        }
        std::string name = raw;
        repo_.count(std::stoi(std::getenv("USER_ID")));
        repo_.find(name);
    }

private:
    Repo &repo_;
};
