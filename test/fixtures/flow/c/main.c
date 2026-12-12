#include <stdlib.h>
#include "repo.h"

int main(int argc, char **argv) {
    if (argc < 3) {
        return 1;
    }
    char *name = argv[1];
    repo_count(atoi(argv[2]));
    repo_find(name);
    return 0;
}
