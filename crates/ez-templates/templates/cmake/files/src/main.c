#include <stdio.h>

#include "greet.h"

int main(int argc, char **argv) {
    char buf[256];
    greeting(argc > 1 ? argv[1] : "world", buf, sizeof buf);
    puts(buf);
    return 0;
}
