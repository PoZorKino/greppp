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
        } else if (i->op == RUN || i->op == WORD_RUN) {
            unsigned last_width = 0;
            unsigned n = 0;
            const unsigned char *bound = reverse ? scan->begin : scan->end;
            while (n < i->limit && p != bound) {
                unsigned c = reverse ? p[-1] : *p;
                if (c < 128) {
                    if (!i->set->possible[c]) {
                        break;
                    }
                    last_width = 1;
                    p += reverse ? -1 : 1;
                } else {
                    c = reverse ? read_back(rx, bound, p, &size)
                                : read_forward(rx, p, bound, &size);
                    if (c > RX_MAX || !rx_wide(i->set, c)) {
                        break;
                    }
                    last_width = size;
                    p = reverse ? p - size : p + size;
                }
                if (++n % 32 == 0 && --scan->fuel < 0) {
                    return -1;
                }
            }
            // The following character must be the final word character.
            // If this run consumed it, reserve exactly that scalar.
            if (i->op == WORD_RUN && n > i->arg) {
                unsigned next = reverse ? read_back(rx, scan->begin, p, &size)
                                        : read_forward(rx, p, scan->end, &size);
                if (!rx_word(next)) {
                    p = reverse ? p + last_width : p - last_width;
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
    if (probe->previous.count && p != scan->begin && !probe->previous.possible[p[-1]]) {
        return 0;
    }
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
AVX static int token_mask(Scan *scan, bool partial) {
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
    if (t->separator && probe->a.count + probe->b.count == 128 && t->min == 1 &&
        t->max == UINT_MAX && t->links) {
        return (unsigned)__builtin_popcountll(starts) > t->links;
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
        } else if ((!partial || start + length < n) && length >= t->min && length <= t->max &&
                   (length - t->min) % t->step == 0) {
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

AVX static inline __m256i table(const unsigned char *data) {
    return _mm256_broadcastsi128_si256(_mm_loadu_si128((const void *)data));
}

AVX static inline unsigned prefix_mask(const Prefixes *prefix, __m256i a, __m256i b, __m256i c) {
    __m256i high = table(prefix->first_high);
    __m256i x = table(prefix->low[0]), y = table(prefix->low[1]), z = table(prefix->low[2]);
    __m256i nibble = _mm256_set1_epi8(15);
    __m256i first = _mm256_and_si256(
        _mm256_shuffle_epi8(high, _mm256_and_si256(nibble, _mm256_srli_epi16(a, 4))),
        _mm256_shuffle_epi8(x, _mm256_and_si256(nibble, a)));
    __m256i rest = _mm256_and_si256(_mm256_shuffle_epi8(y, _mm256_and_si256(nibble, b)),
                                    _mm256_shuffle_epi8(z, _mm256_and_si256(nibble, c)));
    __m256i misses = _mm256_cmpeq_epi8(_mm256_and_si256(first, rest), _mm256_setzero_si256());
    return ~(unsigned)_mm256_movemask_epi8(misses);
}

AVX static inline unsigned prefix_bits(const Prefixes *prefix, const unsigned char *at) {
    return prefix_mask(prefix, _mm256_loadu_si256((const void *)at),
                       _mm256_loadu_si256((const void *)(at + 1)),
                       _mm256_loadu_si256((const void *)(at + 2)));
}

AVX static int vector_alternatives(Scan *scan) {
    const Prefixes *prefix = &scan->rx->probe.prefixes;
    const unsigned char *limit = scan->end - 2;
    for (const unsigned char *p = scan->begin; p < limit;) {
        const unsigned char *at = MIN(p, limit - 32);
        unsigned bits = prefix_bits(prefix, at) & (UINT32_MAX << (p - at));
        while (bits) {
            int hit = confirm(scan, at + __builtin_ctz(bits));
            if (hit) {
                return hit;
            }
            bits &= bits - 1;
        }
        p = at + 32;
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

// Count Unicode scalars while validating the input. Each UTF-8 lead
// predicts the positions of its continuation bytes, including across
// vector boundaries. Check the restricted lead/second-byte pairs separately.
#ifdef VECTOR
AVX static size_t scalar_count(const Rx *rx, const unsigned char *p, const unsigned char *end) {
    if (rx->bytes) {
        return end - p;
    }
    size_t chars = 0;
    unsigned carry = 0;
    while (end - p >= 32) {
        __m256i x = _mm256_loadu_si256((const void *)p);
        unsigned high = _mm256_movemask_epi8(x);
        if (high || carry) {
            unsigned lead =
                high & _mm256_movemask_epi8(_mm256_cmpgt_epi8(x, _mm256_set1_epi8(-65)));
            unsigned three =
                high & _mm256_movemask_epi8(_mm256_cmpgt_epi8(x, _mm256_set1_epi8(-33)));
            unsigned four =
                high & _mm256_movemask_epi8(_mm256_cmpgt_epi8(x, _mm256_set1_epi8(-17)));
            uint64_t need =
                carry | ((uint64_t)lead << 1) | ((uint64_t)three << 2) | ((uint64_t)four << 3);
            if ((unsigned)need != (high ^ lead)) {
                return SIZE_MAX;
            }
            carry = need >> 32;
            __m256i low = _mm256_cmpgt_epi8(_mm256_set1_epi8(-62), x);
            __m256i upper = _mm256_cmpgt_epi8(x, _mm256_set1_epi8(-12));
            if (lead & _mm256_movemask_epi8(_mm256_or_si256(low, upper))) {
                return SIZE_MAX;
            }
            unsigned special =
                four |
                _mm256_movemask_epi8(_mm256_or_si256(_mm256_cmpeq_epi8(x, _mm256_set1_epi8(-32)),
                                                     _mm256_cmpeq_epi8(x, _mm256_set1_epi8(-19))));
            while (special) {
                const unsigned char *q = p + __builtin_ctz(special);
                if (q + 1 == end || (q[0] == 224 && q[1] < 160) || (q[0] == 237 && q[1] >= 160) ||
                    (q[0] == 240 && q[1] < 144) || (q[0] == 244 && q[1] >= 144)) {
                    return SIZE_MAX;
                }
                special &= special - 1;
            }
            chars += 32 - __builtin_popcount(high ^ lead);
        } else {
            chars += 32;
        }
        p += 32;
    }
    for (; carry; carry >>= 1) {
        if (p == end || (*p++ & 192) != 128) {
            return SIZE_MAX;
        }
    }
    while (end - p >= 8) {
        uint64_t block;
        memcpy(&block, p, sizeof block);
        if (block & UINT64_C(0x8080808080808080)) {
            break;
        }
        p += 8;
        chars += 8;
    }
    while (p < end) {
        unsigned width;
        if (read_forward(rx, p, end, &width) == RX_INVALID) {
            return SIZE_MAX;
        }
        p += width;
        chars++;
    }
    return chars;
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
        if (rx->probe.a.possible[*p]) {
            if (t->links && links == t->links) {
                return true;
            }
            const unsigned char *start = p;
            do {
                p++;
            } while (p < end && rx->probe.a.possible[*p]);
            length += p - start;
            continue;
        }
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
        // An ASCII prefix can prove a match in a longer line. For a
        // bounded token, require a separator within the prefix as well.
        bool complement = probe->a.count + probe->b.count == 128;
        if ((probe->tokens.links || !probe->tokens.separator || complement) && len >= 16 &&
            __builtin_cpu_supports("avx2")) {
            Scan prefix = {rx, p, p + MIN(len, 64), 256};
            int result = token_mask(&prefix, len > 64);
            if (result == 1 || (result == 0 && len <= 64)) {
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
            if (left > right) {
                return 0;
            }
#ifdef VECTOR
            if (right - left >= 32 && __builtin_cpu_supports("avx2")) {
                size_t n = scalar_count(rx, left, right);
                return n != SIZE_MAX && n >= probe->span_min && n <= probe->span_max;
            }
#endif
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
        if (probe->prefixes.enabled && len >= 34) {
            return vector_alternatives(&scan);
        }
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

static bool general(RxScratch *s, const char *text, size_t len) {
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

#ifdef VECTOR
// Resolve the CPU and expression shape once at compilation time. In the
// common negative case, these paths touch only the two matching tables.
AVX static bool paired(RxScratch *s, const char *text, size_t len) {
    const Rx *rx = s->rx;
    if (len < rx->minimum) {
        return false;
    }
    const unsigned char *p = (const unsigned char *)text;
    Scan scan = {rx, p, p + len, 256};
    if (len >= 33) {
        int result = vector_pair(&scan);
        if (result >= 0) {
            return result;
        }
        return rx_fallback(s, text, len);
    }
    const Probe *probe = &rx->probe;
    if (len >= 17) {
        __m128i a = _mm_set1_epi8(probe->a.first), b = _mm_set1_epi8(probe->b.first);
        const unsigned char *last = scan.end - 17;
        for (;;) {
            __m128i x = _mm_loadu_si128((const void *)p),
                    y = _mm_loadu_si128((const void *)(p + 1));
            unsigned bits =
                _mm_movemask_epi8(_mm_and_si128(_mm_cmpeq_epi8(a, x), _mm_cmpeq_epi8(b, y)));
            if (bits) {
                break;
            }
            if (p == last) {
                return false;
            }
            p = last;
        }
    }
    while (p + 1 < scan.end) {
        if (p[0] == probe->a.first && p[1] == probe->b.first) {
            int result = confirm(&scan, p);
            if (result) {
                return result > 0 || rx_fallback(s, text, len);
            }
        }
        p++;
    }
    return false;
}

AVX static bool packed(RxScratch *s, const char *text, size_t len) {
    const Rx *rx = s->rx;
    if (len < rx->minimum || len < 3) {
        return false;
    }
    const unsigned char *p = (const unsigned char *)text;
    Scan scan = {rx, p, p + len, 256};
    const Prefixes *prefix = &rx->probe.prefixes;
    if (len < 18) {
        for (; p + 2 < scan.end; p++) {
            unsigned arms = prefix->first_high[*p >> 4] & prefix->low[0][*p & 15];
            if (arms & prefix->low[1][p[1] & 15] & prefix->low[2][p[2] & 15]) {
                int hit = confirm(&scan, p);
                if (hit) {
                    return hit > 0 || rx_fallback(s, text, len);
                }
            }
        }
        return false;
    }
    if (len < 34) {
        unsigned mask = prefix_mask(prefix, short_load(p, scan.end - 2),
                                    short_load(p + 1, scan.end - 1), short_load(p + 2, scan.end));
        for (unsigned bits = fold_mask(mask, 34 - len); bits; bits &= bits - 1) {
            int hit = confirm(&scan, p + __builtin_ctz(bits));
            if (hit) {
                return hit > 0 || rx_fallback(s, text, len);
            }
        }
        return false;
    }
    int hit = vector_alternatives(&scan);
    return hit < 0 ? rx_fallback(s, text, len) : hit;
}

// A pair with multiple possible bytes needs the nibble tables on both
// sides. Reject short lines in one load before entering the verifier.
AVX static bool masked_pair(RxScratch *s, const char *text, size_t len) {
    const Rx *rx = s->rx;
    if (len < rx->minimum || len < 2) {
        return false;
    }
    const unsigned char *p = (const unsigned char *)text;
    Scan scan = {rx, p, p + len, 256};
    if (len >= 33) {
        int result = vector_scan(&scan);
        return result < 0 ? rx_fallback(s, text, len) : result;
    }
    if (len >= 16 && len < 32) {
        int result = short_scan(&scan);
        return result < 0 ? rx_fallback(s, text, len) : result;
    }
    const Probe *probe = &rx->probe;
    for (; p + 1 < scan.end; p++) {
        if (probe->a.possible[*p] && (*p >= 128 || probe->b.possible[p[1]])) {
            int result = confirm(&scan, p);
            if (result) {
                return result > 0 || rx_fallback(s, text, len);
            }
        }
    }
    return false;
}

AVX static bool field(RxScratch *s, const char *text, size_t len) {
    const Rx *rx = s->rx;
    if (len < rx->minimum) {
        return false;
    }
    const Delimiters *f = &rx->probe.field;
    const unsigned char *end = (const unsigned char *)text + len;
    const unsigned char *open = memchr(text, f->open, len);
    if (!open) {
        return false;
    }
    const unsigned char *start = open + 1;
    const unsigned char *close = memchr(start, f->close, end - start);
    if (!close) {
        return false;
    }
    size_t size = close - start;
    if (f->leading_pair) {
        if (!size) {
            return false;
        }
        size_t first = scalar_count(rx, (const unsigned char *)text, open);
        return first >= f->min && first <= f->max && first != SIZE_MAX &&
               scalar_count(rx, start, close) != SIZE_MAX;
    }
    if ((f->open != f->close && memchr(start, f->open, size)) ||
        (f->escape && memchr(start, f->escape, size))) {
        return general(s, text, len);
    }
    size_t count = scalar_count(rx, start, close);
    if (count != SIZE_MAX && count >= f->min && count <= f->max) {
        return true;
    }
    return general(s, text, len);
}

AVX static bool units(RxScratch *s, const char *text, size_t len) {
    const Probe *probe = &s->rx->probe;
    if (len < probe->units) {
        return false;
    }
    const unsigned char *p = (const unsigned char *)text, *end = p + len;
    if (len < 16) {
        return rx_fallback(s, text, len);
    }
    Lookup a = lookup(&probe->a), b = lookup(&probe->b);
    for (;;) {
        __m256i x = len >= 32 ? _mm256_loadu_si256((const void *)p) : short_load(p, end);
        unsigned starts = ~(unsigned)_mm256_movemask_epi8(mask_for(a, x));
        if (starts) {
            unsigned tails = ~(unsigned)_mm256_movemask_epi8(mask_for(b, x));
            if (len < 32) {
                starts = fold_mask(starts, 32 - len);
                tails = fold_mask(tails, 32 - len);
            }
            unsigned ends = starts;
            for (unsigned i = 1; i < probe->units && ends; i++) {
                ends = (ends | ((ends << 1) & tails)) << 1 & starts;
            }
            if (ends && !probe->end_word) {
                return true;
            }
            ends |= (ends << 1) & tails;
            while (ends) {
                const unsigned char *next = p + __builtin_ctz(ends) + 1;
                unsigned size;
                if (next == end || !rx_word(read_forward(s->rx, next, end, &size))) {
                    return true;
                }
                ends &= ends - 1;
            }
        }
        if (end - p <= 32) {
            return false;
        }
        p = MIN(p + 33 - 2 * probe->units, end - 32);
    }
}

AVX static inline uint64_t class_bits(const WordRuns *plan, unsigned index, __m256i a, __m256i b,
                                      unsigned n) {
    Lookup lut = {table(plan->low[index]), table(plan->high[index])};
    unsigned first = ~(unsigned)_mm256_movemask_epi8(mask_for(lut, a));
    if (n < 32) {
        return fold_mask(first, 32 - n);
    }
    uint64_t last = ~(unsigned)_mm256_movemask_epi8(mask_for(lut, b));
    return first | (last << (n - 32));
}

AVX static bool word_match(RxScratch *s, const char *text, size_t len) {
    if (len < s->rx->minimum) {
        return false;
    }
    if (len < 16 || len > 64) {
        return general(s, text, len);
    }
    const unsigned char *p = (const unsigned char *)text;
    __m256i a = len < 32 ? short_load(p, p + len) : _mm256_loadu_si256((const void *)p);
    __m256i b = len > 32 ? _mm256_loadu_si256((const void *)(p + len - 32)) : a;
    if (_mm256_movemask_epi8(_mm256_or_si256(a, b))) {
        return general(s, text, len);
    }
    const WordRuns *plan = &s->rx->probe.words;
    uint64_t words = class_bits(plan, 0, a, b, len);
    uint64_t letters = class_bits(plan, 1, a, b, len);
    uint64_t ends = letters & ~(words >> 1);
    if (!plan->pair) {
        // An unanchored suffix can start exactly min characters from the end.
        for (unsigned width = 1; width < plan->min; width *= 2) {
            letters &= letters << MIN(width, plan->min - width);
        }
        return (letters & ends) != 0;
    }
    // Adding one at each valid start propagates a carry through the run
    // to its first nonmember. Each class is disjoint from the next.
    uint64_t starts = letters & ~(words << 1);
    uint64_t sep = class_bits(plan, 2, a, b, len);
    uint64_t gaps = (letters + starts) & sep;
    uint64_t next = (sep + gaps) & letters;
    return ((letters ^ (letters + next)) & ends) != 0;
}

AVX static bool range_run(RxScratch *s, const char *text, size_t len) {
    const Rx *rx = s->rx;
    unsigned width = rx->run_length;
    if (len < width) {
        return false;
    }
    const ByteSet *set = &rx->probe.a;
    if (len < 16) {
        unsigned count = 0;
        for (size_t i = 0; i < len; i++) {
            count = set->possible[(unsigned char)text[i]] ? count + 1 : 0;
            if (count == width) {
                return true;
            }
        }
        return false;
    }
    const unsigned char *p = (const unsigned char *)text, *end = p + len;
    __m256i base = _mm256_set1_epi8(set->first + 128);
    __m256i limit = _mm256_set1_epi8(set->count - 128);
    for (;;) {
        __m256i x = len >= 32 ? _mm256_loadu_si256((const void *)p) : short_load(p, end);
        unsigned bits = _mm256_movemask_epi8(_mm256_cmpgt_epi8(limit, _mm256_sub_epi8(x, base)));
        if (len < 32) {
            bits = fold_mask(bits, 32 - len);
        }
        if (bits) {
            if (width == 1) {
                return true;
            }
            if (width >= 8) {
                bits &= bits >> 1;
                bits &= bits >> 2;
                bits &= bits >> 4;
                bits &= bits >> (width - 8);
            } else {
                for (unsigned k = 1; k < width; k *= 2) {
                    bits &= bits >> MIN(k, width - k);
                }
            }
            if (bits) {
                return true;
            }
        }
        if (end - p <= 32) {
            return false;
        }
        p = MIN(p + 33 - width, end - 32);
    }
}
#endif

void rx_dispatch(Rx *rx) {
    rx->test = general;
#ifdef VECTOR
    if (!__builtin_cpu_supports("avx2")) {
        return;
    }
    const Probe *probe = &rx->probe;
    if (rx->run && rx->run_length && rx->run_length <= 16 && probe->a.last < 128 &&
        probe->a.last - probe->a.first + 1 == probe->a.count) {
        rx->test = range_run;
    } else if (probe->words.min) {
        rx->test = word_match;
    } else if (probe->field.open) {
        rx->test = field;
    } else if (probe->units) {
        rx->test = units;
    } else if (probe->prefixes.enabled) {
        rx->test = packed;
    } else if (probe->pair && probe->a.count == 1 && probe->b.count == 1 && probe->a.first < 128) {
        rx->test = paired;
    } else if (probe->pair && probe->stride == 1) {
        rx->test = masked_pair;
    }
#endif
}

bool rx_test(RxScratch *s, const char *text, size_t len) {
    return s->rx->test(s, text, len);
}

static inline unsigned collect_lines(RxScratch *s, const RxLine *lines, unsigned first,
                                     unsigned end, unsigned *out) {
    unsigned used = 0;
    LineTest test = s->rx->test;
    for (unsigned i = first; i < end; i++) {
        if (test(s, lines[i].data, lines[i].len)) {
            out[used++] = i + 1;
        }
    }
    return used;
}

#ifdef VECTOR
// Locate the first line ending at or beyond a candidate. Galloping
// from the previous hit avoids walking all intervening line descriptors.
static inline unsigned locate(const RxLine *lines, unsigned row, unsigned end, const char *at) {
    unsigned lo = row, step = 1;
    while (step < end - row && lines[row + step].data <= at) {
        lo = row + step;
        if (step > (end - row) / 2) {
            step = end - row;
            break;
        }
        step *= 2;
    }
    unsigned hi = step < end - row ? row + step : end;
    while (hi - lo > 1) {
        unsigned mid = lo + (hi - lo) / 2;
        if (lines[mid].data <= at) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    return lo;
}

// Negative blocks can cross any number of short lines. A hit always
// goes back to the original, bounded line for exact verification, so a
// prefix crossing LF or a collision in the nibble tables is harmless.
AVX static unsigned sieve(RxScratch *s, const RxLine *lines, unsigned first, unsigned end,
                          unsigned *out) {
    const Rx *rx = s->rx;
    const Probe *probe = &rx->probe;
    LineTest test = rx->test;
    const char *p = lines[first].data;
    const char *limit = lines[end - 1].data + lines[end - 1].len;
    bool packed = probe->prefixes.enabled;
    bool pivot =
        probe->enabled && !rx->anchored && !probe->end && !probe->tokens.token && probe->a.count;
    bool pair = pivot && probe->pair;
    unsigned byte = rx->required;
    if (!pair && pivot && probe->a.count == 1) {
        byte = probe->a.first;
    }
    bool small = pivot && probe->a.count <= 8;
    unsigned gap = packed ? 2 : pair;
    if (limit - p < 32 + gap || (!packed && !small && !pair && !byte)) {
        return collect_lines(s, lines, first, end, out);
    }
    limit -= gap;
    Lookup a = lookup(&probe->a), b = lookup(&probe->b);
    bool exact = pair && probe->a.count == 1 && probe->b.count == 1 && probe->a.first < 128;
    __m256i left = _mm256_set1_epi8(pair ? probe->a.first : byte);
    __m256i right = _mm256_set1_epi8(probe->b.first);
    unsigned used = 0, row = first, checked = 0;
    while (p < limit) {
        const char *at = MIN(p, limit - 32);
        __m256i x = _mm256_loadu_si256((const void *)at);
        unsigned bits;
        if (packed) {
            bits = prefix_bits(&probe->prefixes, (const unsigned char *)at);
        } else if (pair) {
            __m256i y = _mm256_loadu_si256((const void *)(at + 1));
            if (exact) {
                bits = _mm256_movemask_epi8(
                    _mm256_and_si256(_mm256_cmpeq_epi8(x, left), _mm256_cmpeq_epi8(y, right)));
            } else {
                bits = ~(unsigned)_mm256_movemask_epi8(
                    _mm256_or_si256(mask_for(a, x), _mm256_andnot_si256(x, mask_for(b, y))));
            }
        } else if (byte) {
            bits = _mm256_movemask_epi8(_mm256_cmpeq_epi8(x, left));
        } else {
            bits = ~(unsigned)_mm256_movemask_epi8(mask_for(a, x));
        }
        bits &= UINT32_MAX << (p - at);
        if (!bits) {
            p = at + 32;
            continue;
        }
        row = locate(lines, row, end, at + __builtin_ctz(bits));
        if (test(s, lines[row].data, lines[row].len)) {
            out[used++] = row + 1;
        }
        row++;
        if (row == end) {
            break;
        }
        if (++checked >= 8 && checked * 4 > row - first) {
            used += collect_lines(s, lines, row, end, out + used);
            break;
        }
        p = lines[row].data;
    }
    return used;
}
#endif

unsigned rx_collect(RxScratch *s, const RxLine *lines, unsigned first, unsigned end,
                    unsigned *out) {
#ifdef VECTOR
    if (end - first >= 32 && __builtin_cpu_supports("avx2")) {
        return sieve(s, lines, first, end, out);
    }
#endif
    return collect_lines(s, lines, first, end, out);
}
