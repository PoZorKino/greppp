#include "rx_internal.h"
#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
#include <immintrin.h>
#define VECTOR 1
#endif

// Factor a 256-byte predicate into low/high nibble lookup tables. Rows
// with the same set of low nibbles can reuse a bit. In the rare case of
// more than eight rows, merge the rest. Verification removes collisions.
void rx_mask(ByteSet *mask) {
    unsigned rows[8] = {0}, used = 0;
    for (unsigned hi = 0; hi < 16; hi++) {
        unsigned row = 0;
        for (unsigned lo = 0; lo < 16; lo++) {
            unsigned c = hi * 16 + lo;
            if (!mask->possible[c]) {
                continue;
            }
            if (!mask->count++) {
                mask->first = c;
            }
            mask->last = c;
            row |= 1u << lo;
        }
        if (!row) {
            continue;
        }
        unsigned bit = 0;
        while (bit < used && rows[bit] != row) {
            bit++;
        }
        if (bit == 8) {
            bit--;
            mask->merged = true;
        } else if (bit == used) {
            rows[used++] = row;
        }
        mask->high[hi] = 1u << bit;
        for (unsigned lo = 0; lo < 16; lo++) {
            if (row & (1u << lo)) {
                mask->low[lo] |= 1u << bit;
            }
        }
    }
}

static inline unsigned read_forward(const Rx *rx, const unsigned char *p, const unsigned char *end,
                                    unsigned *size) {
    *size = 1;
    if (p == end) {
        return RX_EOF;
    }
    if (*p < 128 || rx->bytes) {
        return *p;
    }
    if (*p >= 194 && *p < 224 && end - p >= 2 && (p[1] & 192) == 128) {
        *size = 2;
        return ((*p & 31) << 6) | (p[1] & 63);
    }
    if (*p >= 224 && *p < 240 && end - p >= 3 && (p[1] & 192) == 128 && (p[2] & 192) == 128) {
        unsigned c = ((*p & 15) << 12) | ((p[1] & 63) << 6) | (p[2] & 63);
        if (c < 2048 || (c >= 0xd800 && c <= 0xdfff)) {
            return RX_INVALID;
        }
        *size = 3;
        return c;
    }
    unsigned c = g_utf8_get_char_validated((const char *)p, MIN(end - p, 4));
    if (c > RX_MAX) {
        return RX_INVALID;
    }
    *size = g_utf8_skip[*p];
    return c;
}

static inline unsigned read_back(const Rx *rx, const unsigned char *begin, const unsigned char *p,
                                 unsigned *size) {
    *size = 1;
    if (p == begin) {
        return RX_EOF;
    }
    if (p[-1] < 128 || rx->bytes) {
        return p[-1];
    }
    const unsigned char *q = p - 1;
    while (q > begin && p - q < 4 && (*q & 0xc0) == 0x80) {
        q--;
    }
    unsigned c = read_forward(rx, q, p, size);
    return *size == p - q ? c : RX_INVALID;
}

typedef struct {
    unsigned pc;
    const unsigned char *p;
} Retry;

typedef struct {
    const Rx *rx;
    const unsigned char *begin, *end;
    int fuel;
} Scan;

// Boolean verification starts at a mandatory pivot. The prefix program
// runs backwards and the suffix forwards. Give up cheaply on ambiguity;
// the DFA or ordered VM handles the entire subject in that case.
static inline int verify(Scan *scan, unsigned pc, const unsigned char *p, bool reverse) {
    const Rx *rx = scan->rx;
    const Inst *code = (const Inst *)rx->program->data;
    Retry choices[48];
    unsigned depth = 0;
    for (;;) {
        if (!pc) {
            return 1;
        }
        if (--scan->fuel < 0) {
            return -1;
        }
        const Inst *i = code + pc;
        unsigned size;
        if (i->op == CHARACTER) {
            unsigned c = reverse ? read_back(rx, scan->begin, p, &size)
                                 : read_forward(rx, p, scan->end, &size);
            if (c < 128 ? i->set->possible[c] : c <= RX_MAX && rx_wide(i->set, c)) {
                p = reverse ? p - size : p + size;
                pc = i->next;
                continue;
            }
        } else if (i->op == RUN) {
            unsigned n = 0;
            const unsigned char *bound = reverse ? scan->begin : scan->end;
            while (n < i->limit && p != bound) {
                unsigned c = reverse ? p[-1] : *p;
                if (c < 128) {
                    if (!i->set->possible[c]) {
                        break;
                    }
                    p += reverse ? -1 : 1;
                } else {
                    c = reverse ? read_back(rx, bound, p, &size)
                                : read_forward(rx, p, bound, &size);
                    if (c > RX_MAX || !rx_wide(i->set, c)) {
                        break;
                    }
                    p = reverse ? p - size : p + size;
                }
                if (++n % 32 == 0 && --scan->fuel < 0) {
                    return -1;
                }
            }
            if (n >= i->arg) {
                pc = i->next;
                continue;
            }
        } else if (i->op == ASSERT) {
            if (i->arg <= EOL) {
                bool beginning = i->arg == START || i->arg == BOL;
                if (p == (beginning ? scan->begin : scan->end)) {
                    pc = i->next;
                    continue;
                }
            } else {
                unsigned prev = read_back(rx, scan->begin, p, &size);
                unsigned c = read_forward(rx, p, scan->end, &size);
                unsigned before = prev == RX_EOF  ? TEXT_START | LINE_START
                                  : prev == '\n'  ? LINE_START
                                  : rx_word(prev) ? PREV_WORD
                                                  : 0;
                if (rx_assert(i->arg, before, c)) {
                    pc = i->next;
                    continue;
                }
            }
        } else if (i->op == SPLIT) {
            if (depth == G_N_ELEMENTS(choices)) {
                return -1;
            }
            choices[depth++] = (Retry){i->next, p};
            pc = i->arg;
            continue;
        } else {
            pc = i->next;
            continue;
        }
        if (!depth) {
            return 0;
        }
        Retry retry = choices[--depth];
        pc = retry.pc;
        p = retry.p;
    }
}

static inline int confirm(Scan *scan, const unsigned char *p) {
    const Probe *probe = &scan->rx->probe;
    if (probe->reverse_first) {
        int hit = verify(scan, probe->backward, p, true);
        return hit == 1 ? verify(scan, probe->forward, p, false) : hit;
    }
    int hit = verify(scan, probe->forward, p, false);
    if (hit != 1 || !probe->backward) {
        return hit;
    }
    return verify(scan, probe->backward, p, true);
}

#ifdef VECTOR
#define AVX __attribute__((target("avx2")))

typedef struct {
    __m256i low, high;
} Lookup;

AVX static inline Lookup lookup(const ByteSet *m) {
    return (Lookup){_mm256_broadcastsi128_si256(_mm_loadu_si128((const void *)m->low)),
                    _mm256_broadcastsi128_si256(_mm_loadu_si128((const void *)m->high))};
}

AVX static inline __m256i mask_for(Lookup lut, __m256i x) {
    __m256i nibble = _mm256_set1_epi8(15);
    __m256i lo = _mm256_shuffle_epi8(lut.low, _mm256_and_si256(nibble, x));
    __m256i hi = _mm256_shuffle_epi8(lut.high, _mm256_and_si256(nibble, _mm256_srli_epi16(x, 4)));
    return _mm256_cmpeq_epi8(_mm256_and_si256(lo, hi), _mm256_setzero_si256());
}

// Each bit denotes a possible start. Intersect shifted masks to
// require a complete run, including runs crossing a vector boundary.
AVX static int vector_runs(Scan *scan) {
    const Probe *probe = &scan->rx->probe;
    const ByteSet *set = &probe->a;
    unsigned width = MIN(probe->stride, 16);
    Lookup lut = lookup(set);
    bool range = set->last - set->first + 1 == set->count;
    const unsigned char *limit = scan->end - width + 1;
    for (const unsigned char *p = scan->begin; p < limit;) {
        const unsigned char *at = MIN(p, scan->end - 32);
        __m256i x = _mm256_loadu_si256((const void *)at);
        if (set->last >= 128 && _mm256_movemask_epi8(x)) {
            return -2;
        }
        unsigned bits;
        if (range && set->count < 256) {
            __m256i shifted = _mm256_sub_epi8(x, _mm256_set1_epi8(set->first + 128));
            bits = _mm256_movemask_epi8(
                _mm256_cmpgt_epi8(_mm256_set1_epi8(set->count - 128), shifted));
        } else {
            bits = ~(unsigned)_mm256_movemask_epi8(mask_for(lut, x));
        }
        unsigned n = 1;
        while (n < width && bits) {
            unsigned step = MIN(n, width - n);
            bits &= bits >> step;
            n += step;
        }
        bits &= UINT32_MAX << (p - at);
        if (bits && scan->rx->run && !set->merged && width == scan->rx->run_length) {
            return 1;
        }
        while (bits) {
            int result = confirm(scan, at + __builtin_ctz(bits));
            if (result) {
                return result;
            }
            bits &= bits - 1;
        }
        p = at + 33 - width;
    }
    return 0;
}

AVX static int vector_pair(Scan *scan) {
    const Probe *probe = &scan->rx->probe;
    __m256i a = _mm256_set1_epi8(probe->a.first), b = _mm256_set1_epi8(probe->b.first);
    for (const unsigned char *p = scan->begin; p < scan->end - 1;) {
        const unsigned char *at = MIN(p, scan->end - 33);
        __m256i x = _mm256_loadu_si256((const void *)at);
        __m256i y = _mm256_loadu_si256((const void *)(at + 1));
        unsigned bits = _mm256_movemask_epi8(
            _mm256_and_si256(_mm256_cmpeq_epi8(x, a), _mm256_cmpeq_epi8(y, b)));
        bits &= UINT32_MAX << (p - at);
        while (bits) {
            int result = confirm(scan, at + __builtin_ctz(bits));
            if (result) {
                return result;
            }
            bits &= bits - 1;
        }
        p = at + 32;
    }
    return 0;
}

// Two overlapping 16-byte loads cover a short line without crossing
// an allocation or mapping boundary. Fold the overlap out of the mask.
AVX static inline __m256i short_load(const unsigned char *p, const unsigned char *end) {
    return _mm256_set_m128i(_mm_loadu_si128((const void *)(end - 16)),
                            _mm_loadu_si128((const void *)p));
}

AVX static inline unsigned fold_mask(unsigned mask, unsigned overlap) {
    return (mask & 65535) | ((mask & 0xffff0000) >> overlap);
}

// Classify up to 64 bytes into token starts and separators. Non-ASCII
// lines use the scalar implementation to count decoded characters.
AVX static int token_mask(Scan *scan) {
    const Probe *probe = &scan->rx->probe;
    const Tokens *t = &probe->tokens;
    const unsigned char *p = scan->begin;
    unsigned n = scan->end - p;
    __m256i a = n < 32 ? short_load(p, scan->end) : _mm256_loadu_si256((const void *)p);
    __m256i b = n > 32 ? _mm256_loadu_si256((const void *)(scan->end - 32)) : a;
    if (_mm256_movemask_epi8(_mm256_or_si256(a, b))) {
        return -1;
    }
    Lookup token = lookup(&probe->a);
    unsigned first = ~(unsigned)_mm256_movemask_epi8(mask_for(token, a));
    uint64_t bits = n < 32 ? fold_mask(first, 32 - n) : first;
    if (n > 32) {
        bits |= (uint64_t)~(unsigned)_mm256_movemask_epi8(mask_for(token, b)) << (n - 32);
    }
    uint64_t starts = bits & ~(bits << 1);
    if (!starts) {
        return 0;
    }
    uint64_t separators = 0;
    if (t->links) {
        Lookup sep = lookup(&probe->b);
        first = ~(unsigned)_mm256_movemask_epi8(mask_for(sep, a));
        separators = n < 32 ? fold_mask(first, 32 - n) : first;
        if (n > 32) {
            separators |= (uint64_t)~(unsigned)_mm256_movemask_epi8(mask_for(sep, b)) << (n - 32);
        }
    }
    unsigned links = 0, end = 0;
    while (starts) {
        unsigned start = __builtin_ctzll(starts);
        uint64_t remaining = ~(bits >> start);
        unsigned length = remaining ? __builtin_ctzll(remaining) : 64;
        if (t->links) {
            if (links && ((~separators >> end) & ((UINT64_C(1) << (start - end)) - 1))) {
                links = 0;
            }
            if (links == t->links) {
                return 1;
            }
            if (length >= t->min && length <= t->max) {
                links++;
            } else {
                links = !t->whole && length >= t->min;
            }
            end = start + length;
        } else if (length >= t->min && length <= t->max && (length - t->min) % t->step == 0) {
            return 1;
        }
        starts &= starts - 1;
    }
    return 0;
}

AVX static int short_scan(Scan *scan) {
    const Probe *probe = &scan->rx->probe;
    const unsigned char *p = scan->begin;
    unsigned n = scan->end - p, overlap = 32 - n;
    __m256i x = _mm256_set_m128i(_mm_loadu_si128((const void *)(scan->end - 16)),
                                 _mm_loadu_si128((const void *)p));
    unsigned mask = ~(unsigned)_mm256_movemask_epi8(mask_for(lookup(&probe->a), x));
    unsigned bits = fold_mask(mask, overlap);
    if (!bits) {
        return 0;
    }
    unsigned high = _mm256_movemask_epi8(x);
    if (probe->pair) {
        unsigned second = ~(unsigned)_mm256_movemask_epi8(mask_for(lookup(&probe->b), x));
        unsigned next = fold_mask(second, overlap);
        bits &= (next >> 1) | fold_mask(high, overlap);
    } else if (probe->stride > 1 && (!high || probe->a.last < 128)) {
        for (unsigned k = 1; k < probe->stride && bits;) {
            unsigned step = MIN(k, probe->stride - k);
            bits &= bits >> step;
            k += step;
        }
        if (bits && scan->rx->run && !probe->a.merged) {
            return 1;
        }
    } else if (probe->previous.count) {
        unsigned prev = ~(unsigned)_mm256_movemask_epi8(mask_for(lookup(&probe->previous), x));
        bits &= 1 | (fold_mask(prev, overlap) << 1);
    }
    while (bits) {
        int result = confirm(scan, p + __builtin_ctz(bits));
        if (result) {
            return result;
        }
        bits &= bits - 1;
    }
    return 0;
}

AVX static int vector_scan(Scan *scan) {
    const unsigned char *p = scan->begin;
    const Probe *probe = &scan->rx->probe;
    Lookup a = lookup(&probe->a), b = lookup(&probe->b), prev = lookup(&probe->previous);
    const unsigned char *limit = scan->end - probe->pair;
    while (p < limit) {
        const unsigned char *at = MIN(p, limit - 32);
        __m256i x = _mm256_loadu_si256((const void *)at);
        __m256i misses = mask_for(a, x);
        if (probe->pair) {
            __m256i y = _mm256_loadu_si256((const void *)(at + 1));
            // If the first scalar is multibyte, the second starts later.
            __m256i bad = _mm256_andnot_si256(x, mask_for(b, y));
            misses = _mm256_or_si256(misses, bad);
        }
        unsigned bits = ~(unsigned)_mm256_movemask_epi8(misses);
        if (bits && probe->previous.count) {
            unsigned preceding = ~(unsigned)_mm256_movemask_epi8(mask_for(prev, x));
            bits &= (preceding << 1) | 1;
        }
        bits &= UINT32_MAX << (p - at);
        while (bits) {
            const unsigned char *hit = at + __builtin_ctz(bits);
            int found = confirm(scan, hit);
            if (found) {
                return found;
            }
            bits &= bits - 1;
        }
        p = at + 32;
    }
    return 0;
}
#endif

static inline bool member(const CharSet *set, unsigned c) {
    if (c < 128) {
        return set->possible[c];
    }
    if (set->bmp && c < 65536) {
        return (set->bmp[c >> 6] >> (c & 63)) & 1;
    }
    return c <= RX_MAX && rx_wide(set, c);
}

// Scan each maximal token once. For unanchored series the first token
// may start partway through a run. Subsequent tokens must start directly
// after a separator, and the final word has no length restriction.
static bool tokens(const Rx *rx, const unsigned char *p, const unsigned char *end) {
    const Tokens *t = &rx->probe.tokens;
    size_t length = 0;
    unsigned links = 0;
    bool left = true;
    while (p < end) {
        unsigned c = *p;
        if (c < 128 || rx->bytes) {
            p++;
        } else {
            unsigned size;
            c = read_forward(rx, p, end, &size);
            p += size;
        }
        if (member(t->token, c)) {
            if (t->links && links == t->links) {
                return true;
            }
            length++;
            continue;
        }
        bool separator = !t->separator || member(t->separator, c);
        if (!separator) {
            links = 0;
        } else if (length) {
            if (!t->links) {
                if (left && length >= t->min && length <= t->max &&
                    (length - t->min) % t->step == 0) {
                    return true;
                }
            } else if (length >= t->min && length <= t->max) {
                links++;
            } else {
                links = !t->whole && length >= t->min;
            }
        }
        length = 0;
        left = separator;
    }
    return !t->links && left && length >= t->min && length <= t->max &&
           (length - t->min) % t->step == 0;
}

static inline int rx_probe(const Rx *rx, const char *text, size_t len) {
    const unsigned char *p = (const unsigned char *)text;
    Scan scan = {rx, p, p + len, 256};
    const Probe *probe = &rx->probe;
    if (probe->tokens.token) {
#ifdef VECTOR
        if ((probe->tokens.links || !probe->tokens.separator) && len >= 16 && len <= 64 &&
            __builtin_cpu_supports("avx2")) {
            int result = token_mask(&scan);
            if (result >= 0) {
                return result;
            }
        }
#endif
        return tokens(rx, p, p + len);
    }
    if (probe->head || probe->tail || probe->span) {
        const unsigned char *left = p, *right = p + len;
        unsigned size;
        if (probe->head) {
            unsigned c = read_forward(rx, left, right, &size);
            if (c < 128 ? !probe->head->possible[c] : c > RX_MAX || !rx_wide(probe->head, c)) {
                return 0;
            }
            left += size;
        }
        if (probe->tail) {
            unsigned c = read_back(rx, p, right, &size);
            if (c < 128 ? !probe->tail->possible[c] : c > RX_MAX || !rx_wide(probe->tail, c)) {
                return 0;
            }
            right -= size;
        }
        if (probe->span) {
            size_t chars = 0;
            while (left < right) {
                if (!rx->bytes && *left >= 128) {
                    if (read_forward(rx, left, right, &size) == RX_INVALID) {
                        return 0;
                    }
                    left += size;
                } else {
                    left++;
                }
                chars++;
            }
            return chars >= probe->span_min && chars <= probe->span_max;
        }
    }
    if (probe->end) {
        return verify(&scan, probe->backward, p + len, true);
    }
    if (rx->anchored) {
        return verify(&scan, probe->forward, p, false);
    }
    if (len <= probe->pair) {
        return 0;
    }
#ifdef VECTOR
    if (len >= 16 && __builtin_cpu_supports("avx2")) {
        if (len < 32) {
            return short_scan(&scan);
        }
        if (probe->stride > 1) {
            int result = vector_runs(&scan);
            if (result != -2) {
                return result;
            }
        }
        if (len > 32 && probe->pair && probe->a.count == 1 && probe->a.first < 128 &&
            probe->b.count == 1) {
            return vector_pair(&scan);
        }
    }
#endif
    if (probe->a.count == 1) {
        const unsigned char *end = p + len - probe->pair;
        while (p < end && (p = memchr(p, probe->a.first, end - p))) {
            if (!probe->pair || *p >= 128 || probe->b.possible[p[1]]) {
                int found = confirm(&scan, p);
                if (found) {
                    return found;
                }
            }
            p++;
        }
        return 0;
    }
#ifdef VECTOR
    if (len >= 32u + probe->pair && __builtin_cpu_supports("avx2")) {
        return vector_scan(&scan);
    }
#endif
    for (; p < scan.end - probe->pair; p++) {
        if (!probe->a.possible[*p]) {
            continue;
        }
        if (probe->previous.count && p != scan.begin && !probe->previous.possible[p[-1]]) {
            continue;
        }
        if (probe->pair && *p < 128 && !probe->b.possible[p[1]]) {
            continue;
        }
        int found = confirm(&scan, p);
        if (found) {
            return found;
        }
    }
    return 0;
}

bool rx_test(RxScratch *s, const char *text, size_t len) {
    const Rx *rx = s->rx;
    if (len < rx->minimum) {
        return false;
    }
    if (rx->required &&
        (!rx->probe.pair && !(rx->probe.a.count == 1 && rx->probe.a.first == rx->required)) &&
        !memchr(text, rx->required, len)) {
        return false;
    }
    if (rx->extended) {
        return rx_find(s, text, len, 0) != NULL;
    }
    if (rx->probe.enabled) {
        int result = rx_probe(rx, text, len);
        if (result >= 0) {
            return result;
        }
    }
    return rx_fallback(s, text, len);
}
