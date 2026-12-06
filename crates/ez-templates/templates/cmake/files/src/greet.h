#ifndef GREET_H
#define GREET_H

#include <stddef.h>

/* Writes "Hello, <name>!" into buf; returns the length it needed. */
int greeting(const char *name, char *buf, size_t size);

#endif
