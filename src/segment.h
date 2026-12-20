#pragma once
#include "gpp.h"

// Immutable segments are published through a SQLite transaction. Zero kind
// means a deletion that masks a record in an older segment.
typedef struct {
    int64_t size, alloc, mtime, ctime;
    uint64_t dev, ino;
    uint32_t offset;
    char kind;
} Doc;

typedef struct {
    Doc doc;
    char *path;
} Entry;

typedef struct {
    int64_t alloc, apparent;
    uint32_t first, count;
} Usage;

typedef struct {
    GMappedFile *map;
    const Doc *docs;
    const char *strings;
    size_t bytes;
    unsigned count, width;
    const uint64_t *blocks;
    const uint64_t *letters;
    const Usage *usage;
    unsigned groups;
} Segment;

// ASCII upper and lower case share the same bit. Always admit non-ASCII
// filenames so that Unicode case folding stays with the regex engine.
static inline uint32_t letters(const char *name) {
    uint32_t mask = 0;
    for (; *name; name++) {
        if ((unsigned char)*name >= 128) {
            return UINT32_MAX;
        }
        mask |= UINT32_C(1) << (*name & 31);
    }
    return mask;
}

GPtrArray *segments(int64_t root);
const char *doc_path(const Segment *s, unsigned i);
unsigned lower_bound(const Segment *s, const char *path);
void write_segment(int64_t root, GArray *entries, bool names, int64_t limit);
void select_files(GPtrArray *segments, const char *path, Literals literals, GPtrArray *files,
                  PublishFiles publish, void *data);
void discard_segments(int64_t root);
void clean_segments(void);
