#pragma once
#include "gpp.h"

typedef struct Rx Rx;
typedef struct RxScratch RxScratch;

// Compiled programs are immutable. Every worker owns a separate scratch area.
char *rx_escape(const char *literal);
Rx *rx_compile(const char *pattern, bool fold, bool bytes, bool word);
void rx_free(Rx *rx);
RxScratch *rx_worker(const Rx *rx);
void rx_release(RxScratch *scratch);
int rx_group(const Rx *rx, const char *name);
unsigned rx_groups(const Rx *rx);
unsigned rx_required(const Rx *rx);
bool rx_needs_buffer(const Rx *rx);

typedef struct {
    const char *data;
    size_t len;
} RxLine;

// Return one-based matching line numbers in input order. The output
// buffer must have space for count entries. Lines are consecutive slices
// of a single buffer, separated by exactly one LF excluded from len.
unsigned rx_select(RxScratch *scratch, const RxLine *lines, unsigned count, unsigned *out);

// Boolean search of one line, with the LF separator excluded.
bool rx_test(RxScratch *scratch, const char *text, size_t len);
const size_t *rx_find(RxScratch *scratch, const char *text, size_t len, size_t start);
