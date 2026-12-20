#include "match.h"
#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
#include <immintrin.h>
#define HAVE_AVX2 1
#endif

static unsigned rarity(unsigned char c) {
    const char *alphabet = " etaoinshrdlucmfwypvbgkjqxz";
    const char *at = strchr(alphabet, c | 32);
    return at ? (unsigned)(at - alphabet) : 12;
}

// Extract a mandatory three-byte window from an ASCII range run, e.g.
// the last letter, delimiter and first digit in [a-z]+:[0-9]+.
static bool range(const char *p) {
    return p[0] == '[' && g_ascii_isalnum(p[1]) && p[2] == '-' && g_ascii_isalnum(p[3]) &&
           p[4] == ']' && p[1] <= p[3];
}

static bool property(const char *p, unsigned char *lo, unsigned char *hi) {
    if (!strncmp(p, "\\p{Lu}", 6)) {
        *lo = 'A';
        *hi = 'Z';
        return true;
    }
    if (!strncmp(p, "\\p{Ll}", 6)) {
        *lo = 'a';
        *hi = 'z';
        return true;
    }
    if (!strncmp(p, "\\p{Nd}", 6)) {
        *lo = '0';
        *hi = '9';
        return true;
    }
    return false;
}

// Follow a chain of mandatory ASCII ranges and separators. A trailing
// group of simple alternatives cannot bypass an earlier separator.
static unsigned char separator(const char *p) {
    unsigned char best = 0;
    while (range(p)) {
        p += 5;
        if (*p == '+') {
            p++;
        }
        if (*p == '\\' && p[1] == '.') {
            p += 2;
        } else if (*p && strchr("@:/=#%", *p)) {
            best = *p++;
        } else {
            break;
        }
        if (*p && strchr("*?{", *p)) {
            return 0;
        }
    }
    if (!strchr(p, '|')) {
        return best;
    }
    if (*p != '(') {
        return 0;
    }
    p++;
    while (g_ascii_isalnum(*p) || *p == '|') {
        p++;
    }
    return *p == ')' && !p[1] ? best : 0;
}

Filter range_filter(const char *p) {
    Filter f = {0};
    if (strstr(p, "(?") || strstr(p, "(*")) {
        return f;
    }
    bool anchored = *p == '^';
    if (anchored) {
        p++;
    }
    f.required = separator(p);
    if (f.required) {
        f.len = 1;
        return f;
    }
    if (strchr(p, '|')) {
        return f;
    }
    if (property(p, &f.low[0], &f.high[0]) && property(p + 6, &f.low[1], &f.high[1]) &&
        (!p[12] || !strchr("*?{", p[12]))) {
        f.unicode = true;
        f.len = 2;
        if (f.low[0] != f.low[1] && p[12] == '+' && p[13] && strchr(" _@:/=-", p[13]) &&
            !(p[14] && strchr("*?{", p[14]))) {
            f.delimiter = p[13];
            if (!anchored && property(p + 14, &f.tail_low, &f.tail_high)) {
                f.exact = !p[20] || (p[20] == '+' && !p[21]);
            }
        }
        return f;
    }
    if (!range(p)) {
        return f;
    }
    const char *q = p + 5;
    long min = 1;
    if (*q == '+') {
        q++;
    } else if (*q == '{' && g_ascii_isdigit(q[1])) {
        char *end;
        min = strtol(q + 1, &end, 10);
        if (*end == ',') {
            end++;
            while (g_ascii_isdigit(*end)) {
                end++;
            }
        }
        if (*end != '}' || min < 1) {
            return f;
        }
        q = end + 1;
    } else if (*q == '*' || *q == '?') {
        return f;
    }
    if ((*q == '_' || *q == ':' || *q == '-' || *q == '/' || *q == '=') && range(q + 1) &&
        !(q[6] && strchr("*?{", q[6]))) {
        f.low[0] = p[1];
        f.high[0] = p[3];
        f.low[1] = f.high[1] = *q;
        f.low[2] = q[2];
        f.high[2] = q[4];
        f.len = 3;
    } else if (min >= 3) {
        memset(f.low, p[1], 3);
        memset(f.high, p[3], 3);
        f.len = 3;
    }
    return f;
}

Filter make_filter(char **needles, bool fold) {
    Filter f = {0};
    if (!needles) {
        return f;
    }
    const char *p = needles[0];
    size_t n = strlen(p);
    for (unsigned i = 1; needles[i]; i++) {
        size_t j = 0;
        while (j < n && p[j] == needles[i][j]) {
            j++;
        }
        n = j;
    }
    if (n < 2) {
        // Alternatives may share a suffix even when they start differently.
        n = strlen(p);
        for (unsigned i = 1; needles[i]; i++) {
            size_t j = 0, other = strlen(needles[i]);
            while (j < n && j < other && p[strlen(p) - 1 - j] == needles[i][other - 1 - j]) {
                j++;
            }
            n = j;
        }
        p += strlen(p) - n;
        f.suffix = true;
    }
    if (n < 2 || memchr(p, '\n', n)) {
        return f;
    }
    f.text = p;
    f.len = n;
    f.folded = fold;
    // Pick two relatively uncommon bytes at different positions.
    for (unsigned i = 1; i < MIN(n, 64); i++) {
        if (rarity(p[i]) > rarity(p[f.left])) {
            f.left = i;
        }
    }
    f.right = f.left ? 0 : 1;
    for (unsigned i = 0; i < MIN(n, 64); i++) {
        if (i != f.left && p[i] != p[f.left] && rarity(p[i]) > rarity(p[f.right])) {
            f.right = i;
        }
    }
    return f;
}

static bool contains_bytes(const char *data, size_t len, const char *pattern, size_t size) {
    while (len >= size) {
        const char *p = memchr(data, *pattern, len - size + 1);
        if (!p) {
            return false;
        }
        if (!memcmp(p, pattern, size)) {
            return true;
        }
        len -= p - data + 1;
        data = p + 1;
    }
    return false;
}

bool filter_safe(const Filter *f, const char *data, size_t len) {
    if (!f->len) {
        return false;
    }
    if (!f->folded) {
        return true;
    }
    for (unsigned i = 0; i < f->len; i++) {
        unsigned c = f->text[i] | 32;
        if (c == 'k' && contains_bytes(data, len, "\xe2\x84\xaa", 3)) {
            return false;
        }
        if (c == 's' && contains_bytes(data, len, "\xc5\xbf", 2)) {
            return false;
        }
    }
    return true;
}

static bool at(const Filter *f, const char *s) {
    if (!f->text) {
        for (size_t i = 0; i < f->len; i++) {
            if (f->unicode && (unsigned char)s[i] >= 128) {
                continue;
            }
            if ((unsigned char)s[i] < f->low[i] || (unsigned char)s[i] > f->high[i]) {
                return false;
            }
        }
        return true;
    }
    if (!f->folded) {
        return !memcmp(s, f->text, f->len);
    }
    for (size_t i = 0; i < f->len; i++) {
        if (g_ascii_tolower(s[i]) != g_ascii_tolower(f->text[i])) {
            return false;
        }
    }
    return true;
}

static const char *scalar(const Filter *f, const char *p, size_t n) {
    while (n >= f->len) {
        if (at(f, p)) {
            return p;
        }
        p++;
        n--;
    }
    return NULL;
}

#ifdef HAVE_AVX2
__attribute__((target("avx2"))) static const char *vector_range(const Filter *f, const char *p,
                                                                size_t n) {
    // Shift the inclusive ASCII range to start at -128, then one
    // signed comparison tests both bounds. A high byte may be part
    // of any Unicode property and must survive the prefilter.
    __m256i shift[3], limit[3];
    for (int i = 0; i < 3; i++) {
        shift[i] = _mm256_set1_epi8(-128 - f->low[i]);
        limit[i] = _mm256_set1_epi8(-127 + f->high[i] - f->low[i]);
    }
    while (n >= 31 + f->len) {
        __m256i mask = _mm256_set1_epi8(-1);
        for (unsigned i = 0; i < 3; i++) {
            if (i == 2 && f->unicode) {
                break;
            }
            __m256i v = _mm256_loadu_si256((const __m256i *)(p + i));
            __m256i inside = _mm256_cmpgt_epi8(limit[i], _mm256_add_epi8(v, shift[i]));
            // movemask only observes the most significant bit.
            if (f->unicode) {
                inside = _mm256_or_si256(inside, v);
            }
            mask = _mm256_and_si256(mask, inside);
        }
        unsigned hits = _mm256_movemask_epi8(mask);
        if (hits) {
            return p + __builtin_ctz(hits);
        }
        p += 32;
        n -= 32;
    }
    return scalar(f, p, n);
}

__attribute__((target("avx2"))) static const char *vector_find(const Filter *f, const char *p,
                                                               size_t n) {
    if (!f->text) {
        return vector_range(f, p, n);
    }
    int fold = f->folded ? 32 : 0;
    __m256i mask = _mm256_set1_epi8(fold);
    __m256i a = _mm256_set1_epi8(f->text[f->left] | fold);
    __m256i b = _mm256_set1_epi8(f->text[f->right] | fold);
    // Most of a source file contains neither literal. Check four vectors
    // per branch and return to the ordered scan at the first possible hit.
    if (!fold) {
        while (n >= 127 + f->len) {
            __m256i any = _mm256_setzero_si256();
            for (unsigned i = 0; i < 128; i += 32) {
                __m256i x = _mm256_loadu_si256((const void *)(p + i + f->left));
                __m256i y = _mm256_loadu_si256((const void *)(p + i + f->right));
                __m256i hit = _mm256_and_si256(_mm256_cmpeq_epi8(x, a), _mm256_cmpeq_epi8(y, b));
                any = _mm256_or_si256(any, hit);
            }
            if (_mm256_movemask_epi8(any)) {
                break;
            }
            p += 128;
            n -= 128;
        }
    }
    while (n >= 31 + f->len) {
        __m256i x = _mm256_loadu_si256((const __m256i *)(p + f->left));
        __m256i y = _mm256_loadu_si256((const __m256i *)(p + f->right));
        x = _mm256_cmpeq_epi8(_mm256_or_si256(x, mask), a);
        y = _mm256_cmpeq_epi8(_mm256_or_si256(y, mask), b);
        unsigned bits = _mm256_movemask_epi8(_mm256_and_si256(x, y));
        while (bits) {
            unsigned i = __builtin_ctz(bits);
            if (at(f, p + i)) {
                return p + i;
            }
            bits &= bits - 1;
        }
        p += 32;
        n -= 32;
    }
    return scalar(f, p, n);
}

__attribute__((target("avx2,popcnt"))) static unsigned line_count(const char *p, size_t n) {
    unsigned count = 0;
    __m256i lf = _mm256_set1_epi8('\n');
    while (n >= 128) {
        for (unsigned i = 0; i < 4; i++) {
            __m256i x = _mm256_loadu_si256((const void *)(p + i * 32));
            count += __builtin_popcount(_mm256_movemask_epi8(_mm256_cmpeq_epi8(lf, x)));
        }
        p += 128;
        n -= 128;
    }
    while (n >= 32) {
        __m256i x = _mm256_loadu_si256((const __m256i *)p);
        count += __builtin_popcount(_mm256_movemask_epi8(_mm256_cmpeq_epi8(lf, x)));
        p += 32;
        n -= 32;
    }
    while (n--) {
        count += *p++ == '\n';
    }
    return count;
}
#endif

unsigned newlines(const char *data, size_t len) {
#ifdef HAVE_AVX2
    if (__builtin_cpu_supports("avx2") && __builtin_cpu_supports("popcnt")) {
        return line_count(data, len);
    }
#endif
    unsigned n = 0;
    for (size_t i = 0; i < len; i++) {
        n += data[i] == '\n';
    }
    return n;
}

static const char *candidate(const Filter *f, const char *data, size_t len) {
    if (f->required) {
        return memchr(data, f->required, len);
    }
#ifdef HAVE_AVX2
    if (__builtin_cpu_supports("avx2")) {
        return vector_find(f, data, len);
    }
#endif
    return scalar(f, data, len);
}

// For a flat disjunction of literals, test each branch at the shared
// prefix or suffix instead of rescanning the entire line.
static bool branch_at(const Filter *f, const char *data, size_t len, const char *hit) {
    uint64_t tag = 0;
    if (f->tagged) {
        const char *p = hit;
        if (f->suffix) {
            if ((size_t)(hit - data) + f->len < sizeof tag) {
                return false;
            }
            p = hit + f->len - sizeof tag;
        } else if ((size_t)(data + len - hit) < sizeof tag) {
            return false;
        }
        memcpy(&tag, p, sizeof tag);
    }
    for (const Branch *choice = f->choices; choice->text; choice++) {
        if (f->tagged && tag != choice->tag) {
            continue;
        }
        size_t n = choice->length;
        size_t back = f->suffix ? n - f->len : 0;
        if ((size_t)(hit - data) >= back && n <= (size_t)(data + len - hit) + back &&
            !memcmp(hit - back, choice->text, n)) {
            return true;
        }
    }
    return false;
}

const char *candidate_line(const Filter *f, const char *data, size_t len, unsigned *skipped,
                           bool *certain) {
    const char *hit = candidate(f, data, len);
    *certain = f->exact && !f->unicode;
    if (f->choices) {
        while (hit && !branch_at(f, data, len, hit)) {
            hit = candidate(f, hit + 1, data + len - hit - 1);
        }
        *certain = true;
    }
    // Leave non-ASCII property runs to the full Unicode matcher.
    if (f->delimiter) {
        const char *end = data + len;
        while (hit) {
            if ((unsigned char)hit[0] >= 128 || (unsigned char)hit[1] >= 128) {
                break;
            }
            const char *q = hit + 2;
            while (q < end && *q >= f->low[1] && *q <= f->high[1]) {
                q++;
            }
            if (q < end && (unsigned char)*q >= 128) {
                break;
            }
            if (q < end && *q == f->delimiter) {
                if (f->exact && end - q >= 2 && q[1] >= f->tail_low && q[1] <= f->tail_high) {
                    *certain = true;
                }
                break;
            }
            hit = candidate(f, hit + 1, end - hit - 1);
        }
    }
    // For literal.*literal the first prefix leaves the entire remaining
    // line available to the second literal. Let the engine handle UTF-8.
    while (hit && f->following) {
        const char *rest = hit + f->len;
        const char *end = data + len;
        const char *nl = memchr(rest, '\n', end - rest);
        size_t n = (nl ? nl : end) - rest;
        if (contains_bytes(rest, n, f->following, strlen(f->following))) {
            *certain = true;
            for (size_t i = 0; i < n; i++) {
                if ((unsigned char)rest[i] >= 128) {
                    *certain = false;
                    break;
                }
            }
            break;
        }
        hit = nl ? candidate(f, nl + 1, end - nl - 1) : NULL;
    }
    if (!hit) {
        return NULL;
    }
#ifdef __linux__
    const char *prev = memrchr(data, '\n', hit - data);
    hit = prev ? prev + 1 : data;
#else
    while (hit > data && hit[-1] != '\n') {
        hit--;
    }
#endif
    if (skipped) {
        *skipped += newlines(data, hit - data);
    }
    return hit;
}

const char *next_line(const Filter *f, const char *data, size_t len, unsigned *skipped) {
    bool certain;
    return candidate_line(f, data, len, skipped, &certain);
}
