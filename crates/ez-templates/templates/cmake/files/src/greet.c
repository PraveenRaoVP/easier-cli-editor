#include "greet.h"

#include <stdio.h>

int greeting(const char *name, char *buf, size_t size) {
    return snprintf(buf, size, "Hello, %s!", name);
}
