#include <stdio.h>
#include <string.h>

#include "greet.h"

int main(void) {
    char buf[64];
    greeting("ez", buf, sizeof buf);
    if (strcmp(buf, "Hello, ez!") != 0) {
        fprintf(stderr, "unexpected greeting: %s\n", buf);
        return 1;
    }
    return 0;
}
