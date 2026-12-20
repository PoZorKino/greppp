#pragma once
#include "regex.h"

enum { RX_MAX = 0x10ffff, RX_INVALID = 0x110000, RX_EOF = 0x110001, RX_LIMIT = 200000 };

typedef struct {
    uint32_t lo, hi;
} Range;

typedef struct {
    uint64_t ascii[2];
    unsigned char possible[256];
    GArray *ranges;
    bool word, word_only;
    uint64_t *bmp;
} CharSet;

static inline bool ascii_in(const CharSet *set, unsigned c) {
    return (set->ascii[c >> 6] >> (c & 63)) & 1;
}

static inline Range interval(const GArray *a, unsigned i) {
    return g_array_index(a, Range, i);
}

bool rx_equiv(unsigned a, unsigned b, bool bytes);
bool rx_wide(const CharSet *set, uint32_t c);
bool rx_word(uint32_t c);
void rx_check_word(CharSet *set);
void rx_set_free(void *p);
CharSet *rx_set(GPtrArray *sets);
void rx_union(CharSet *left, const CharSet *right);
void rx_normalize(CharSet *set);
void rx_range(CharSet *set, unsigned lo, unsigned hi);
void rx_negate(CharSet *set);
void rx_fold(CharSet *set, bool bytes);
void rx_combine(CharSet *left, CharSet *right, char op);
bool rx_property(CharSet *set, const char *name, bool ascii);

typedef enum {
    START,
    END,
    BOL,
    EOL,
    BOUNDARY,
    NONBOUNDARY,
    WORD_START,
    WORD_END,
    LEFT,
    RIGHT
} Assertion;

typedef enum {
    ACCEPT,
    CHARACTER,
    SPLIT,
    SAVE,
    ASSERT,
    RUN,
    WORD_RUN,
    BACKREF,
    AHEAD,
    NOT_AHEAD,
    BEHIND,
    NOT_BEHIND,
    ATOMIC_GROUP,
    GUARD
} Op;

typedef struct {
    Op op;
    unsigned next, arg;
    const CharSet *set;
    unsigned limit;
} Inst;

typedef struct {
    unsigned char possible[256];
    unsigned char low[16], high[16];
    unsigned count, first, last;
    bool merged;
} ByteSet;

// A bounded series of tokens, with an optional separator class.
typedef struct {
    const CharSet *token, *separator;
    unsigned min, max, step, links;
    bool whole;
} Tokens;

// Each bit represents one alternative. Keeping the branch identities
// across three byte positions rejects combinations from different arms.
typedef struct {
    uint8_t first_high[16], low[3][16];
    bool enabled;
} Prefixes;

typedef struct {
    unsigned char open, close, escape;
    unsigned min, max;
    bool leading_pair;
} Delimiters;

typedef struct {
    unsigned min;
    bool pair;
    uint8_t low[3][16], high[3][16];
} WordRuns;

typedef struct {
    Delimiters field;
    WordRuns words;
    Prefixes prefixes;
    Tokens tokens;
    ByteSet a, b, previous;
    unsigned backward, forward;
    bool pair, enabled, end, reverse_first;
    unsigned stride;
    const CharSet *head, *tail;
    bool span;
    unsigned units;
    bool end_word;
    unsigned span_min, span_max;
} Probe;

typedef bool (*LineTest)(RxScratch *, const char *, size_t);
unsigned rx_collect(RxScratch *s, const RxLine *lines, unsigned first, unsigned end, unsigned *out);
void rx_dispatch(Rx *rx);

struct Rx {
    LineTest test;
    GArray *program;
    GHashTable *names;
    GPtrArray *sets;
    unsigned entry, slots, guards;
    bool extended;
    bool bytes;
    unsigned minimum;
    unsigned char required;
    bool anchored;
    bool needs_buffer;
    const CharSet *run;
    unsigned run_length;
    bool boundaries;
    Probe probe;
};

void rx_mask(ByteSet *mask);

typedef struct {
    unsigned pc;
    unsigned slot;
    size_t old;
} Frame;

typedef struct {
    unsigned *pc;
    size_t *caps;
    unsigned count, capacity;
} List;

typedef struct Cache Cache;

typedef struct RxBatch RxBatch;
void rx_batch_free(RxBatch *batch);

struct RxScratch {
    const Rx *rx;
    const Inst *code;
    unsigned *seen, stamp;
    Frame *stack;
    List lists[2];
    size_t *result;
    Cache *cache;
    RxBatch *batch;
};

bool rx_fallback(RxScratch *s, const char *text, size_t len);
bool rx_assert(Assertion a, unsigned before, unsigned c);

enum { TEXT_START = 1, LINE_START = 2, PREV_WORD = 4 };
