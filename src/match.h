#pragma once
#include "gpp.h"
#include "regex.h"

typedef struct {
    size_t start, end;
    GString *replacement;
} Match;

typedef struct {
    const char *text;
    size_t length;
    uint64_t tag;
} Branch;

typedef struct {
    const char *text;
    size_t len;
    unsigned left, right;
    bool folded;
    unsigned char low[3], high[3];
    bool unicode, exact;
    unsigned char tail_low, tail_high;
    unsigned char delimiter;
    unsigned char required;
    Branch *choices;
    const char *following;
    bool suffix;
    bool tagged;
} Filter;

typedef struct {
    Rx *rx;
    RxScratch *scratch;
    char *pattern;
    bool across, bytes;
    Literals literals;
    Filter filter;
} Matcher;

Filter make_filter(char **needles, bool fold);
Filter range_filter(const char *pattern);
bool filter_safe(const Filter *filter, const char *data, size_t len);
unsigned newlines(const char *data, size_t len);
const char *next_line(const Filter *filter, const char *data, size_t len, unsigned *skipped);
const char *candidate_line(const Filter *filter, const char *data, size_t len, unsigned *skipped,
                           bool *certain);

Matcher compile(void);
bool line_matches(Matcher *m, const char *data, size_t len);
Matcher worker_matcher(const Matcher *source);
void free_worker(Matcher *m);
void free_matcher(Matcher *m);
bool print_matches(Matcher *m, const char *name, const char *data, size_t len, bool filenames);
bool print_batches(Matcher *m, const char *data, size_t len);
bool print_large(Matcher *m, const char *data, size_t len, bool binary_check, int fd);
void matches(Matcher *m, GArray *hits, const char *data, size_t len, size_t offset, bool first);
bool rewrite(Matcher *m, const char *path, const char *data, size_t len, struct stat *original,
             int64_t *total);
