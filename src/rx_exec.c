#include "rx_internal.h"

static inline unsigned context(const Rx *rx, unsigned c) {
    if (c == '\n') {
        return LINE_START;
    }
    return rx->boundaries && rx_word(c) ? PREV_WORD : 0;
}

bool rx_assert(Assertion a, unsigned before, unsigned c) {
    switch (a) {
    case START:
        return before & TEXT_START;
    case END:
        return c == RX_EOF;
    case BOL:
        return before & LINE_START;
    case EOL:
        return c == '\n' || c == RX_EOF;
    case LEFT:
        return !(before & PREV_WORD);
    case RIGHT:
        return !rx_word(c);
    case WORD_START:
        return !(before & PREV_WORD) && rx_word(c);
    case WORD_END:
        return (before & PREV_WORD) && !rx_word(c);
    case BOUNDARY:
        return !!(before & PREV_WORD) != rx_word(c);
    case NONBOUNDARY:
        return !!(before & PREV_WORD) == rx_word(c);
    }
    return false;
}

static inline unsigned decode(const Rx *rx, const char *s, size_t n, unsigned *width) {
    *width = 1;
    if (!n) {
        return RX_EOF;
    }
    unsigned c = (unsigned char)*s;
    if (c < 128 || rx->bytes) {
        return c;
    }
    c = g_utf8_get_char_validated(s, MIN(n, 4));
    if (c > RX_MAX) {
        return RX_INVALID;
    }
    *width = g_utf8_skip[(unsigned char)*s];
    return c;
}

static inline bool accepts(const CharSet *s, unsigned c) {
    return c < 128 ? ascii_in(s, c) : c <= RX_MAX && rx_wide(s, c);
}

// A state is the ordered set of PCs after consuming a character, plus
// the context needed by assertions at the following position. A boolean
// query can ignore captures and share a state across many different lines.
enum { DFA_STATES = 510, DFA_BUCKETS = 1024, DFA_HIT = UINT16_MAX, DFA_WIDE = 4096 };

typedef struct {
    unsigned count, before;
    unsigned *pc;
    uint16_t eof;
} State;

typedef struct {
    unsigned c;
    uint16_t state, next;
} WideEdge;

struct Cache {
    State *states[DFA_STATES + 1];
    unsigned count, storage;
    uint16_t buckets[DFA_BUCKETS];
    WideEdge wide[DFA_WIDE];
    uint16_t ascii[(DFA_STATES + 1) * 128];
};

RxScratch *rx_worker(const Rx *rx) {
    RxScratch *s = g_new0(RxScratch, 1);
    s->rx = rx;
    s->code = (const Inst *)rx->program->data;
    return s;
}

void rx_release(RxScratch *s) {
    if (!s) {
        return;
    }
    rx_batch_free(s->batch);
    if (s->cache) {
        for (unsigned i = 1; i <= s->cache->count; i++) {
            g_free(s->cache->states[i]->pc);
            g_free(s->cache->states[i]);
        }
        g_free(s->cache);
    }
    for (unsigned i = 0; i < 2; i++) {
        g_free(s->lists[i].pc);
        g_free(s->lists[i].caps);
    }
    g_free(s->stack);
    g_free(s->result);
    g_free(s->seen);
    g_free(s);
}

static void init(RxScratch *s) {
    if (!s->seen) {
        unsigned n = s->rx->program->len;
        s->seen = g_new0(unsigned, n);
        s->stack = g_new(Frame, n + 1);
        s->result = g_new(size_t, s->rx->slots);
        for (unsigned i = 0; i < 2; i++) {
            s->lists[i].pc = g_new(unsigned, n + 1);
        }
    }
}

static void advance(RxScratch *s) {
    if (!++s->stamp) {
        memset(s->seen, 0, s->rx->program->len * sizeof(unsigned));
        s->stamp = 1;
    }
}

// A split schedules the lower priority alternative for later. SAVE is
// unwound on that same stack, so alternatives never leak their captures.
// Only the highest priority thread at a PC can affect a regular match.
static bool closure(RxScratch *s, unsigned pc, unsigned before, unsigned c, size_t pos,
                    size_t *caps, unsigned slots, List *next) {
    unsigned depth = 0;
    Frame *stack = s->stack;
    for (;;) {
        while (s->seen[pc] != s->stamp) {
            s->seen[pc] = s->stamp;
            const Inst *i = s->code + pc;
            switch (i->op) {
            case SPLIT:
                stack[depth++] = (Frame){.pc = i->arg};
                pc = i->next;
                continue;
            case ASSERT:
                if (!rx_assert(i->arg, before, c)) {
                    break;
                }
                pc = i->next;
                continue;
            case SAVE:
                if (i->arg < slots) {
                    stack[depth++] = (Frame){UINT_MAX, i->arg, caps[i->arg]};
                    caps[i->arg] = pos;
                }
                pc = i->next;
                continue;
            case ACCEPT:
                if (slots) {
                    if (s->result != caps) {
                        memcpy(s->result, caps, slots * sizeof(size_t));
                    }
                    s->result[1] = pos;
                }
                return true;
            case AHEAD:
            case NOT_AHEAD:
            case BEHIND:
            case NOT_BEHIND:
            case ATOMIC_GROUP:
            case GUARD:
            case BACKREF:
            case WORD_RUN:
            case RUN:
                g_assert_not_reached();
            case CHARACTER:
                if (!accepts(i->set, c)) {
                    break;
                }
                if (slots) {
                    if (next->count >= next->capacity) {
                        next->capacity = MAX(4, next->capacity * 2);
                        next->caps = g_renew(size_t, next->caps, (size_t)slots * next->capacity);
                    }
                    memcpy(next->caps + (size_t)slots * next->count, caps, slots * sizeof(size_t));
                }
                next->pc[next->count++] = i->next;
                break;
            }
            break;
        }
        while (depth && stack[depth - 1].pc == UINT_MAX) {
            Frame f = stack[--depth];
            caps[f.slot] = f.old;
        }
        if (!depth) {
            return false;
        }
        pc = stack[--depth].pc;
    }
}

static bool pike_search(RxScratch *s, const char *text, size_t len, size_t start, unsigned slots) {
    init(s);
    const Rx *rx = s->rx;
    List *current = s->lists, *next = current + 1;
    current->count = 0;
    unsigned before = TEXT_START | LINE_START;
    if (start) {
        size_t prev = start - 1;
        if (!rx->bytes) {
            while (prev && start - prev < 4 && (text[prev] & 0xc0) == 0x80) {
                prev--;
            }
        }
        unsigned width;
        unsigned c = decode(rx, text + prev, start - prev, &width);
        before = context(rx, prev + width == start ? c : RX_INVALID);
    }
    bool found = false;
    for (size_t pos = start; pos <= len;) {
        unsigned width;
        unsigned c = decode(rx, text + pos, len - pos, &width);
        advance(s);
        next->count = 0;
        for (unsigned j = 0; j < current->count; j++) {
            size_t *caps = slots ? current->caps + (size_t)j * slots : NULL;
            if (closure(s, current->pc[j], before, c, pos, caps, slots, next)) {
                if (!slots) {
                    return true;
                }
                found = true;
                break;
            }
        }
        // New starts have lower priority than any live earlier start.
        if (!found && len - pos >= rx->minimum) {
            if (slots) {
                memset(s->result, 255, slots * sizeof(size_t));
                s->result[0] = pos;
            }
            if (closure(s, rx->entry, before, c, pos, s->result, slots, next)) {
                if (!slots) {
                    return true;
                }
                found = true;
            }
        }
        if ((found && !next->count) || pos == len) {
            break;
        }
        before = context(rx, c);
        pos += width;
        List *swap = current;
        current = next;
        next = swap;
    }
    return found;
}

// Captures influence subsequent matches in extended programs. Two threads
// at the same instruction can no longer be merged by the Thompson VM.
// Store only changed slots at each choice point, including empty-loop guards.
typedef struct {
    unsigned pc, mark;
    size_t pos;
} Retry;

typedef struct {
    unsigned slot;
    size_t value;
} Undo;

typedef struct {
    RxScratch *worker;
    const char *text;
    size_t len;
    GArray *choices, *changes;
    uint64_t remaining;
} Search;

static void rollback(Search *search, unsigned mark) {
    GArray *changes = search->changes;
    while (changes->len > mark) {
        Undo u = g_array_index(changes, Undo, changes->len - 1);
        search->worker->result[u.slot] = u.value;
        g_array_set_size(changes, changes->len - 1);
    }
}

static size_t preceding(const Search *search, size_t pos) {
    size_t prev = pos - 1;
    const Rx *rx = search->worker->rx;
    if (!rx->bytes) {
        while (prev && pos - prev < 4 && (search->text[prev] & 0xc0) == 0x80) {
            prev--;
        }
        unsigned width;
        decode(rx, search->text + prev, pos - prev, &width);
        if (prev + width != pos) {
            return pos - 1;
        }
    }
    return prev;
}

static bool same_capture(Search *search, const Inst *i, size_t *pos) {
    const Rx *rx = search->worker->rx;
    const size_t *span = search->worker->result + i->arg;
    if (span[0] == SIZE_MAX || span[1] == SIZE_MAX || span[1] < span[0]) {
        return false;
    }
    size_t n = span[1] - span[0];
    if (search->remaining < n) {
        fail("regex work limit exceeded");
    }
    search->remaining -= n;
    if (!i->limit) {
        if (n > search->len - *pos || memcmp(search->text + span[0], search->text + *pos, n)) {
            return false;
        }
        *pos += n;
        return true;
    }
    for (size_t p = span[0]; p < span[1];) {
        if (*pos == search->len) {
            return false;
        }
        unsigned a, b;
        unsigned x = decode(rx, search->text + p, span[1] - p, &a);
        unsigned y = decode(rx, search->text + *pos, search->len - *pos, &b);
        if (!rx_equiv(x, y, rx->bytes)) {
            return false;
        }
        p += a;
        *pos += b;
    }
    return true;
}

// Only nested assertions and atomic groups recurse. Repetitions and
// alternatives use an explicit stack shared by all subprograms.
static bool execute(Search *search, unsigned pc, size_t pos, size_t *end) {
    RxScratch *s = search->worker;
    const Rx *rx = s->rx;
    GArray *stack = search->choices;
    unsigned base = stack->len, mark = search->changes->len;
    for (;;) {
        if (!search->remaining-- || stack->len + search->changes->len > 4000000) {
            fail("regex work limit exceeded");
        }
        const Inst *i = s->code + pc;
        pc = i->next;
        unsigned width;
        switch (i->op) {
        case ACCEPT:
            *end = pos;
            g_array_set_size(stack, base);
            return true;
        case CHARACTER: {
            unsigned c = decode(rx, search->text + pos, search->len - pos, &width);
            if (!accepts(i->set, c)) {
                break;
            }
            pos += width;
            continue;
        }
        case ASSERT: {
            unsigned before = TEXT_START | LINE_START;
            if (pos) {
                size_t prev = preceding(search, pos);
                before = context(rx, decode(rx, search->text + prev, pos - prev, &width));
            }
            unsigned c = decode(rx, search->text + pos, search->len - pos, &width);
            if (!rx_assert(i->arg, before, c)) {
                break;
            }
            continue;
        }
        case SPLIT: {
            Retry retry = {i->arg, search->changes->len, pos};
            g_array_append_val(stack, retry);
            continue;
        }
        case GUARD:
        case SAVE: {
            Undo undo = {i->arg, s->result[i->arg]};
            if (i->op == GUARD && undo.value == pos) {
                break;
            }
            g_array_append_val(search->changes, undo);
            s->result[i->arg] = pos;
            continue;
        }
        case BACKREF:
            if (!same_capture(search, i, &pos)) {
                break;
            }
            continue;
        case ATOMIC_GROUP:
        case AHEAD:
        case NOT_AHEAD:
        case BEHIND:
        case NOT_BEHIND: {
            size_t start = pos, finish;
            unsigned back = i->limit;
            while (back && start) {
                if (!search->remaining--) {
                    fail("regex work limit exceeded");
                }
                start = preceding(search, start);
                back--;
            }
            bool matched = !back && execute(search, i->arg, start, &finish);
            if (matched == (i->op == NOT_AHEAD || i->op == NOT_BEHIND)) {
                break;
            }
            if (i->op == ATOMIC_GROUP) {
                pos = finish;
            }
            continue;
        }
        case WORD_RUN:
        case RUN:
            g_assert_not_reached();
        }
        if (stack->len == base) {
            rollback(search, mark);
            return false;
        }
        Retry retry = g_array_index(stack, Retry, stack->len - 1);
        g_array_set_size(stack, stack->len - 1);
        rollback(search, retry.mark);
        pc = retry.pc;
        pos = retry.pos;
    }
}

static const size_t *extended_search(RxScratch *s, const char *text, size_t len, size_t start) {
    const Rx *rx = s->rx;
    unsigned slots = rx->slots + rx->guards;
    if (!s->result) {
        s->result = g_new(size_t, slots);
    }
    memset(s->result, 255, slots * sizeof(size_t));
    g_autoptr(GArray) stack = g_array_new(false, false, sizeof(Retry));
    g_autoptr(GArray) changes = g_array_new(false, false, sizeof(Undo));
    Search search = {s, text, len, stack, changes, 10000000 + UINT64_C(64) * (len - start)};
    for (size_t pos = start; pos <= len - rx->minimum;) {
        s->result[0] = pos;
        if (execute(&search, rx->entry, pos, s->result + 1)) {
            return s->result;
        }
        if (pos == len) {
            break;
        }
        unsigned width;
        decode(rx, text + pos, len - pos, &width);
        pos += width;
    }
    return NULL;
}

const size_t *rx_find(RxScratch *s, const char *text, size_t len, size_t start) {
    const Rx *rx = s->rx;
    if (start > len || len - start < rx->minimum) {
        return NULL;
    }
    if (rx->required && !memchr(text + start, rx->required, len - start)) {
        return NULL;
    }
    if (rx->extended) {
        return extended_search(s, text, len, start);
    }
    return pike_search(s, text, len, start, rx->slots) ? s->result : NULL;
}

static unsigned intern(Cache *cache, unsigned before, const unsigned *pc, unsigned count) {
    unsigned hash = before;
    for (unsigned i = 0; i < count; i++) {
        hash = (hash ^ pc[i]) * 16777619u;
    }
    unsigned bucket = hash & (DFA_BUCKETS - 1);
    while (cache->buckets[bucket]) {
        unsigned id = cache->buckets[bucket];
        State *state = cache->states[id];
        if (state->count == count && state->before == before &&
            (!count || !memcmp(state->pc, pc, count * sizeof(unsigned)))) {
            return id;
        }
        bucket = (bucket + 1) & (DFA_BUCKETS - 1);
    }
    if (cache->count == DFA_STATES || cache->storage + count > 262144) {
        return 0;
    }
    State *state = g_new0(State, 1);
    state->before = before;
    state->count = count;
    state->pc = g_memdup2(pc, count * sizeof(unsigned));
    cache->storage += count;
    unsigned id = ++cache->count;
    cache->states[id] = state;
    cache->buckets[bucket] = id;
    return id;
}

static unsigned transition(RxScratch *s, unsigned id, unsigned c) {
    State *state = s->cache->states[id];
    advance(s);
    List *next = s->lists;
    next->count = 0;
    for (unsigned j = 0; j <= state->count; j++) {
        unsigned pc = j == state->count ? s->rx->entry : state->pc[j];
        if (closure(s, pc, state->before, c, 0, NULL, 0, next)) {
            return DFA_HIT;
        }
    }
    if (c == RX_EOF) {
        return 1;
    }
    return intern(s->cache, context(s->rx, c), next->pc, next->count);
}

static bool cached(RxScratch *s, const char *text, size_t len) {
    if (!s->cache) {
        init(s);
        s->cache = g_new0(Cache, 1);
        intern(s->cache, TEXT_START | LINE_START, NULL, 0);
    }
    Cache *cache = s->cache;
    // Store row offsets so each ASCII transition depends on one load.
    unsigned row = 128;
    for (size_t i = 0; i < len;) {
        unsigned byte = (unsigned char)text[i];
        if (byte < 128) {
            uint16_t *edge = &cache->ascii[row + byte];
            if (!*edge) {
                unsigned next = transition(s, row >> 7, byte);
                if (!next) {
                    return pike_search(s, text, len, 0, 0);
                }
                *edge = next == DFA_HIT ? DFA_HIT : next << 7;
            }
            row = *edge;
            if (row == DFA_HIT) {
                return true;
            }
            i++;
        } else {
            unsigned width;
            unsigned c = decode(s->rx, text + i, len - i, &width);
            unsigned id = row >> 7;
            WideEdge *edge = &cache->wide[((c * 2654435761u) ^ id) & (DFA_WIDE - 1)];
            if (edge->state != id || edge->c != c) {
                *edge = (WideEdge){c, id, transition(s, id, c)};
            }
            if (edge->next == DFA_HIT) {
                return true;
            }
            if (!edge->next) {
                return pike_search(s, text, len, 0, 0);
            }
            row = edge->next << 7;
            i += width;
        }
    }
    State *last = cache->states[row >> 7];
    if (!last->eof) {
        last->eof = transition(s, row >> 7, RX_EOF);
    }
    return last->eof == DFA_HIT;
}

bool rx_fallback(RxScratch *s, const char *text, size_t len) {
    const Rx *rx = s->rx;
    if (rx->run) {
        if (!rx->run_length) {
            return true;
        }
        unsigned n = 0;
        for (size_t i = 0; i < len;) {
            unsigned width;
            unsigned c = decode(rx, text + i, len - i, &width);
            n = accepts(rx->run, c) ? n + 1 : 0;
            if (n >= rx->run_length) {
                return true;
            }
            i += width;
        }
        return false;
    }
    return cached(s, text, len);
}
