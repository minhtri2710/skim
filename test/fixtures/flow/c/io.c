#include <stdio.h>
#include <stdlib.h>
#include <string.h>

void list_dir(void) {
    char buf[64];
    char cmd[128];
    fgets(buf, sizeof(buf), stdin);
    strcpy(cmd, "ls ");
    strcat(cmd, buf);
    system(cmd);
}

void kill_job(void) {
    char buf[64];
    char cmd[128];
    fgets(buf, sizeof(buf), stdin);
    snprintf(cmd, sizeof(cmd), "kill %d", atoi(buf));
    system(cmd);
}
