#include "rx_internal.h"

typedef struct {
    const char *name;
    const Range *table;
    unsigned count;
} Category;

#include "unicode.inc"

static bool contains(const Range *r, unsigned n, unsigned c) {
    unsigned lo = 0;
    while (lo < n) {
        unsigned mid = (lo + n) / 2;
        if (c < r[mid].lo) {
            n = mid;
        } else if (c > r[mid].hi) {
            lo = mid + 1;
        } else {
            return true;
        }
    }
    return false;
}

void rx_check_word(CharSet *s) {
    s->word_only = true;
    unsigned j = 0;
    for (unsigned i = 0; i < s->ranges->len; i++) {
        Range r = interval(s->ranges, i);
        while (j < G_N_ELEMENTS(WORD) && WORD[j].hi < r.lo) {
            j++;
        }
        if (j == G_N_ELEMENTS(WORD) || WORD[j].lo > r.lo || WORD[j].hi < r.hi) {
            s->word_only = false;
            break;
        }
    }
    s->word = s->ranges->len == G_N_ELEMENTS(WORD) && !memcmp(WORD, s->ranges->data, sizeof WORD);
}

bool rx_wide(const CharSet *s, uint32_t c) {
    if (s->bmp && c < 65536) {
        return (s->bmp[c >> 6] >> (c & 63)) & 1;
    }
    if (s->word) {
        return rx_word(c);
    }
    return contains((const Range *)s->ranges->data, s->ranges->len, c);
}

bool rx_word(uint32_t c) {
    if (c < 128) {
        return g_ascii_isalnum(c) || c == '_';
    }
    if (c < 65536) {
        return (word_bmp[c >> 6] >> (c & 63)) & 1;
    }
    return contains(WORD, G_N_ELEMENTS(WORD), c);
}

CharSet *rx_set(GPtrArray *sets) {
    CharSet *s = g_new0(CharSet, 1);
    s->ranges = g_array_new(false, false, sizeof(Range));
    g_ptr_array_add(sets, s);
    return s;
}

void rx_set_free(void *p) {
    CharSet *s = p;
    g_free(s->bmp);
    g_array_unref(s->ranges);
    g_free(s);
}

void rx_range(CharSet *s, unsigned lo, unsigned hi) {
    Range r = {lo, hi};
    g_array_append_val(s->ranges, r);
}

void rx_union(CharSet *a, const CharSet *b) {
    g_array_append_vals(a->ranges, b->ranges->data, b->ranges->len);
}

static int by_low(const void *x, const void *y) {
    return (int)((const Range *)x)->lo - (int)((const Range *)y)->lo;
}

void rx_normalize(CharSet *s) {
    GArray *a = s->ranges;
    if (a->len > 1) {
        g_array_sort(a, by_low);
    }
    Range *r = (Range *)a->data;
    unsigned n = 0;
    for (unsigned i = 0; i < a->len; i++) {
        if (n && r[i].lo <= r[n - 1].hi + 1) {
            r[n - 1].hi = MAX(r[n - 1].hi, r[i].hi);
        } else {
            r[n++] = r[i];
        }
    }
    g_array_set_size(a, n);
    s->ascii[0] = s->ascii[1] = 0;
    for (unsigned i = 0; i < n && r[i].lo < 128; i++) {
        for (unsigned j = r[i].lo; j <= MIN(127, r[i].hi); j++) {
            s->ascii[j >> 6] |= UINT64_C(1) << (j & 63);
        }
    }
}

// Sweep the two sets in lockstep. Every endpoint toggles membership.
void rx_combine(CharSet *a, CharSet *b, char op) {
    rx_normalize(a);
    rx_normalize(b);
    GArray *out = g_array_new(false, false, sizeof(Range));
    unsigned i = 0, j = 0, start = 0;
    bool inside = false;
    while (i < 2 * a->ranges->len || j < 2 * b->ranges->len) {
        unsigned x = RX_EOF, y = RX_EOF;
        if (i < 2 * a->ranges->len) {
            Range r = interval(a->ranges, i / 2);
            x = i % 2 ? r.hi + 1 : r.lo;
        }
        if (j < 2 * b->ranges->len) {
            Range r = interval(b->ranges, j / 2);
            y = j % 2 ? r.hi + 1 : r.lo;
        }
        if (x <= y) {
            i++;
        }
        if (y <= x) {
            j++;
        }
        unsigned edge = MIN(x, y);
        bool take = (op == '&' ? i & j : op == '-' ? i & ~j : i ^ j) & 1;
        if (take && !inside) {
            start = edge;
        }
        if (inside && !take) {
            Range r = {start, edge - 1};
            g_array_append_val(out, r);
        }
        inside = take;
    }
    g_array_unref(a->ranges);
    a->ranges = out;
    rx_normalize(a);
}

void rx_negate(CharSet *s) {
    rx_normalize(s);
    GArray *old = s->ranges;
    s->ranges = g_array_new(false, false, sizeof(Range));
    unsigned next = 0;
    for (unsigned i = 0; i < old->len; i++) {
        Range r = interval(old, i);
        if (next < r.lo) {
            rx_range(s, next, r.lo - 1);
        }
        next = r.hi + 1;
    }
    if (next <= RX_MAX) {
        rx_range(s, next, RX_MAX);
    }
    g_array_unref(old);
    rx_normalize(s);
}

bool rx_equiv(unsigned a, unsigned b, bool bytes) {
    if (a == b) {
        return true;
    }
    if (bytes || (a < 128 && b < 128)) {
        return g_ascii_tolower(a) == g_ascii_tolower(b);
    }
    unsigned low = 0, high = G_N_ELEMENTS(folds);
    while (low < high) {
        unsigned mid = (low + high) / 2;
        if (folds[mid].lo < a) {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    for (; low < G_N_ELEMENTS(folds) && folds[low].lo == a; low++) {
        if (folds[low].hi == b) {
            return true;
        }
    }
    return false;
}

void rx_fold(CharSet *s, bool bytes) {
    rx_normalize(s);
    unsigned n = s->ranges->len;
    for (unsigned i = 0; i < n; i++) {
        Range r = interval(s->ranges, i);
        unsigned lo = 0, hi = G_N_ELEMENTS(folds);
        while (lo < hi) {
            unsigned mid = (lo + hi) / 2;
            if (folds[mid].lo < r.lo) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        for (; lo < G_N_ELEMENTS(folds) && folds[lo].lo <= r.hi; lo++) {
            unsigned v = folds[lo].hi;
            if (!bytes || (v < 128 && folds[lo].lo < 128)) {
                rx_range(s, v, v);
            }
        }
    }
    rx_normalize(s);
}

static bool posix(CharSet *s, const char *name) {
    static const struct {
        const char *name, *pairs;
    } sets[] = {{"alpha", "AZaz"},   {"alnum", "09AZaz"}, {"ascii", "\001\177"},
                {"digit", "09"},     {"blank", "\t\t  "}, {"cntrl", "\001\037\177\177"},
                {"graph", "!~"},     {"lower", "az"},     {"print", " ~"},
                {"space", "\t\r  "}, {"upper", "AZ"},     {"word", "09AZ__az"},
                {"xdigit", "09AFaf"}};

    if (eq(name, "punct")) {
        for (unsigned i = 0; i < 128; i++) {
            if (g_ascii_ispunct(i)) {
                rx_range(s, i, i);
            }
        }
        return true;
    }
    for (unsigned i = 0; i < G_N_ELEMENTS(sets); i++) {
        if (!eq(name, sets[i].name)) {
            continue;
        }
        if (eq(name, "ascii") || eq(name, "cntrl")) {
            rx_range(s, 0, 0);
        }
        for (const char *p = sets[i].pairs; *p; p += 2) {
            rx_range(s, p[0], p[1]);
        }
        return true;
    }
    return false;
}

bool rx_property(CharSet *s, const char *name, bool ascii) {
    if (ascii) {
        return posix(s, name);
    }

    static const struct {
        const char *alias, *key;
    } aliases[] = {{"letter", "l"},
                   {"uppercaseletter", "lu"},
                   {"lowercaseletter", "ll"},
                   {"titlecaseletter", "lt"},
                   {"modifierletter", "lm"},
                   {"otherletter", "lo"},
                   {"mark", "m"},
                   {"combiningmark", "m"},
                   {"number", "n"},
                   {"decimalnumber", "nd"},
                   {"digit", "nd"},
                   {"letternumber", "nl"},
                   {"othernumber", "no"},
                   {"punctuation", "p"},
                   {"punct", "p"},
                   {"symbol", "s"},
                   {"mathsymbol", "sm"},
                   {"currencysymbol", "sc"},
                   {"separator", "z"},
                   {"spaceseparator", "zs"},
                   {"other", "c"},
                   {"control", "cc"},
                   {"cntrl", "cc"},
                   {"format", "cf"},
                   {"privateuse", "co"},
                   {"lowercase", "ll"},
                   {"lower", "ll"},
                   {"whitespace", "space"},
                   {"w", "word"},
                   {"alpha", "alphabetic"}};

    char normalized[64];
    unsigned n = 0;
    for (; *name; name++) {
        if (strchr(" -_", *name)) {
            continue;
        }
        if (n + 1 >= sizeof normalized) {
            return false;
        }
        normalized[n++] = g_ascii_tolower(*name);
    }
    normalized[n] = 0;
    if (!n) {
        return false;
    }
    const char *key = normalized;
    for (unsigned i = 0; i < G_N_ELEMENTS(aliases); i++) {
        if (eq(key, aliases[i].alias)) {
            key = aliases[i].key;
        }
    }
    if (eq(key, "any")) {
        rx_range(s, 0, RX_MAX);
    } else if (eq(key, "ascii")) {
        rx_range(s, 0, 127);
    } else if (eq(key, "word")) {
        g_array_append_vals(s->ranges, WORD, G_N_ELEMENTS(WORD));
    } else if (eq(key, "nd")) {
        g_array_append_vals(s->ranges, DIGIT, G_N_ELEMENTS(DIGIT));
    } else if (eq(key, "alphabetic")) {
        g_array_append_vals(s->ranges, ALPHABETIC, G_N_ELEMENTS(ALPHABETIC));
    } else if (eq(key, "space")) {
        static const Range spaces[] = {{9, 13},          {32, 32},         {133, 133},
                                       {160, 160},       {5760, 5760},     {0x2000, 0x200a},
                                       {0x2028, 0x2029}, {0x202f, 0x202f}, {0x205f, 0x205f},
                                       {0x3000, 0x3000}};
        g_array_append_vals(s->ranges, spaces, G_N_ELEMENTS(spaces));
    } else {
        bool upper = eq(key, "upper") || eq(key, "uppercase");
        for (unsigned i = 0; i < G_N_ELEMENTS(categories); i++) {
            const Category *cat = categories + i;
            if (g_str_has_prefix(cat->name, key) ||
                (upper && (eq(cat->name, "lu") || eq(cat->name, "lt")))) {
                g_array_append_vals(s->ranges, cat->table, cat->count);
            }
        }
    }
    return s->ranges->len != 0;
}
