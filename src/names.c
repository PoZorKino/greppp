#include "segment.h"
#include "regex.h"
#include <inttypes.h>
#include <math.h>

typedef struct {
    char *path;
    int64_t size, time;
    bool dir;
} Row;

typedef struct {
    GPtrArray *words;
    char kind;
    bool *literal, *fold;
    uint32_t required;
    int64_t size, since;
} Filters;

static int64_t quantity(const char *arg, bool age) {
    char *end;
    double value = g_ascii_strtod(arg, &end);
    if (end == arg || value < 0 || !isfinite(value)) {
        fail("invalid quantity: %s", arg);
    }
    const char *units = age ? "smhdwy" : "bkmgt";
    static const int64_t seconds[] = {1, 60, 3600, 86400, 604800, 31536000};
    char unit = *end ? g_ascii_tolower(*end++) : (age ? 'd' : 'b');
    const char *p = strchr(units, unit);
    if (!p || (*end && (age || g_ascii_strcasecmp(end, "b")))) {
        fail("invalid unit: %s", arg);
    }
    value *= age ? seconds[p - units] : 1LL << (10 * (p - units));
    if (value >= 9223372036854775808.) {
        fail("quantity too large");
    }
    return value;
}

static Filters filters(void) {
    Filters f = {.words = g_ptr_array_new_with_free_func((GDestroyNotify)rx_free)};
    if (opt.cmd == DU) {
        return f;
    }
    if (opt.types->len) {
        const char *t = item(opt.types, opt.types->len - 1);
        if (!eq(t, "file") && !eq(t, "dir") && !eq(t, "link") && !eq(t, "f") && !eq(t, "d") &&
            !eq(t, "l")) {
            fail("expected -t f, d or l");
        }
        f.kind = *t;
    }
    if (opt.size) {
        f.size = quantity(opt.size + (*opt.size == '-' || *opt.size == '+'), false);
    }
    if (opt.changed) {
        f.since = time(NULL) - quantity(opt.changed, true);
    }
    f.literal = g_new(bool, opt.paths->len);
    f.fold = g_new(bool, opt.paths->len);
    each (i, opt.paths) {
        char *word = item(opt.paths, i);
        f.literal[i] = !opt.regex && g_str_is_ascii(word);
        if (f.literal[i] && !opt.path && !strchr(word, '/')) {
            f.required |= letters(word);
        }
        f.fold[i] = !upper(word);
        g_autofree char *pattern = opt.regex ? g_strdup(word) : rx_escape(word);
        Rx *re = rx_compile(pattern, f.fold[i], false, false);
        if (!re) {
            fail("invalid or unsupported filename regex: %s", word);
        }
        g_ptr_array_add(f.words, re);
    }
    return f;
}

static bool matches_ext(const char *name) {
    if (!opt.extensions->len) {
        return true;
    }
    const char *ext = strrchr(name, '.');
    if (!ext) {
        return false;
    }
    each (i, opt.extensions) {
        g_auto(GStrv) parts = g_strsplit(item(opt.extensions, i), ",", -1);
        for (char **p = parts; *p; p++) {
            if (!g_ascii_strcasecmp(ext + 1, *p + (**p == '.'))) {
                return true;
            }
        }
    }
    return false;
}

static bool name_matches(RxScratch *worker, const char *name) {
    size_t n = strlen(name);
    if (memchr(name, '\n', n)) {
        return rx_find(worker, name, n, 0) != NULL;
    }
    return rx_test(worker, name, n);
}

static bool folded_contains(const char *s, const char *needle, RxScratch *fallback) {
    if (!*needle) {
        return true;
    }
    for (; *s; s++) {
        if ((unsigned char)*s >= 128) {
            return name_matches(fallback, s);
        }
        if (g_ascii_tolower(*s) != *needle) {
            continue;
        }
        unsigned j = 1;
        while (needle[j] && g_ascii_tolower(s[j]) == needle[j]) {
            j++;
        }
        if (!needle[j]) {
            return true;
        }
    }
    return false;
}

static bool accept(Filters *f, RxScratch **workers, const char *path, char kind, int64_t size,
                   int64_t mtime) {
    if (f->kind && f->kind != kind) {
        return false;
    }
    if (opt.size && (kind == 'd' || (*opt.size == '-' ? size > f->size : size < f->size))) {
        return false;
    }
    if (opt.changed && mtime < f->since) {
        return false;
    }
    const char *name = base(path);
    if (!allowed(path) || !matches_ext(name)) {
        return false;
    }
    each (i, f->words) {
        const char *word = item(opt.paths, i);
        const char *hay = opt.path || strchr(word, '/') ? path : name;
        RxScratch *re = workers[i];
        bool hit = f->literal[i]
                       ? (f->fold[i] ? folded_contains(hay, word, re) : strstr(hay, word) != NULL)
                       : name_matches(re, hay);
        if (!hit) {
            return false;
        }
    }
    return true;
}

static void free_row(void *p) {
    Row *r = p;
    g_free(r->path);
    g_free(r);
}

static int compare(gconstpointer a, gconstpointer b) {
    const Row *x = *(Row *const *)a, *y = *(Row *const *)b;
    int diff = 0;
    if (opt.cmd == DU || (opt.sort && eq(opt.sort, "size"))) {
        diff = (x->size < y->size) - (x->size > y->size);
    } else if (opt.sort && eq(opt.sort, "name")) {
        diff = strcmp(base(x->path), base(y->path));
    } else if (opt.sort && !eq(opt.sort, "path")) {
        diff = (x->time < y->time) - (x->time > y->time);
    }
    return diff ? diff : strcmp(x->path, y->path);
}

static char *human(int64_t n) {
    if (opt.bytes) {
        return g_strdup_printf("%" PRId64, n);
    }
    double v = n;
    const char *u = "BKMGTPE";
    while (v >= 1024 && u[1]) {
        v /= 1024;
        u++;
    }
    return g_strdup_printf(*u != 'B' && v < 10 ? "%.1f%c" : "%.0f%c", v, *u);
}

static void show(Row *r) {
    g_autofree char *size = human(r->size);
    const char *path = r->path;
    if (opt.cmd == DU) {
        printf("%8s  ", size);
    } else {
        if (!opt.absolute) {
            path = relative(cwd, path);
        }
        if (opt.details) {
            time_t when = r->time;
            char date[32] = "";
            struct tm *utc = gmtime(&when);
            if (utc) {
                strftime(date, sizeof(date), "%Y-%m-%d %H:%M", utc);
            }
            printf("%7s  %s  ", r->dir ? "-" : size, date);
        }
    }
    bool color = opt.cmd == FIND && r->dir && opt.color;
    printf("%s%s%s%s\n", color ? "\033[34m" : "", path, r->dir ? "/" : "", color ? "\033[0m" : "");
}

static void accumulate(GPtrArray *rows, GHashTable *dirs, const char *path, bool folder,
                       int64_t size) {
    const char *part = path;
    for (int64_t level = 0; level < MAX(opt.depth, 1); level++) {
        const char *slash = strchr(part, '/');
        g_autofree char *key = slash ? g_strndup(path, slash - path) : g_strdup(path);
        Row *r = g_hash_table_lookup(dirs, key);
        if (!r) {
            r = g_new0(Row, 1);
            r->path = g_steal_pointer(&key);
            r->dir = folder || slash;
            g_ptr_array_add(rows, r);
            g_hash_table_insert(dirs, r->path, r);
        }
        r->size += size;
        if (!slash) {
            break;
        }
        part = slash + 1;
    }
}

typedef struct {
    Filters *filters;
    const Segment *seg;
    size_t skip;
    unsigned lo, hi, count;
    GPtrArray *rows;
    GHashTable *shadow;
} FindBlock;

static void find_block(unsigned i, void *data) {
    FindBlock *b = (FindBlock *)data + i;
    const Segment *s = b->seg;
    g_autofree RxScratch **workers = g_new(RxScratch *, b->filters->words->len);
    each (j, b->filters->words) {
        workers[j] = rx_worker(g_ptr_array_index(b->filters->words, j));
    }
    if (!opt.count) {
        b->rows = g_ptr_array_new();
    }
    unsigned words = (s->count + 63) / 64;
    for (unsigned start = b->lo; start < b->hi;) {
        unsigned w = start / 64;
        unsigned end = MIN((w + 1) * 64, b->hi);
        uint64_t bits = UINT64_MAX << (start % 64);
        if (end % 64) {
            bits &= (UINT64_C(1) << (end % 64)) - 1;
        }
        start = end;
        for (uint32_t mask = b->filters->required; mask && bits && s->letters; mask &= mask - 1) {
            bits &= s->letters[__builtin_ctz(mask) * words + w];
        }
        while (bits) {
            unsigned j = w * 64 + __builtin_ctzll(bits);
            bits &= bits - 1;
            const Doc *d = s->docs + j;
            if (!d->kind) {
                continue;
            }
            const char *file = doc_path(s, j);
            if (b->shadow && g_hash_table_contains(b->shadow, file)) {
                continue;
            }
            int64_t time = d->mtime / 1000000000;
            if (!accept(b->filters, workers, file + b->skip, d->kind, d->size, time)) {
                continue;
            }
            b->count++;
            if (!opt.count) {
                Row *r = g_new(Row, 1);
                *r = (Row){g_strdup(file), d->size, time, d->kind == 'd'};
                g_ptr_array_add(b->rows, r);
            }
        }
    }
    each (j, b->filters->words) {
        rx_release(workers[j]);
    }
}

static unsigned find_range(Filters *f, Segment *s, size_t skip, unsigned lo, unsigned hi,
                           GHashTable *shadow, GPtrArray *rows) {
    if (lo >= hi) {
        return 0;
    }
    unsigned n = MIN(32, (hi - lo + 4095) / 4096);
    if (__builtin_popcount(f->required) >= 5 && hi - lo <= 200000) {
        n = MIN(n, 4);
    }
    FindBlock blocks[32];
    size_t span = hi - lo;
    for (unsigned i = 0; i < n; i++) {
        blocks[i] = (FindBlock){.filters = f,
                                .seg = s,
                                .skip = skip,
                                .lo = lo + span * i / n,
                                .hi = lo + span * (i + 1) / n,
                                .shadow = shadow};
    }
    parallel_for(n, find_block, blocks);
    unsigned count = 0;
    for (unsigned i = 0; i < n; i++) {
        count += blocks[i].count;
        if (blocks[i].rows) {
            g_ptr_array_extend_and_steal(rows, blocks[i].rows);
        }
    }
    return count;
}

int names(void) {
    int64_t start = g_get_monotonic_time();
    if (opt.sort && !eq(opt.sort, "size") && !eq(opt.sort, "path") && !eq(opt.sort, "name") &&
        !eq(opt.sort, "time") && !eq(opt.sort, "mtime") && !eq(opt.sort, "date")) {
        fail("invalid sort: %s", opt.sort);
    }
    Filters f = filters();
    g_autofree char *path = canonical(opt.dir);
    struct stat st;
    if (stat(path, &st) || !S_ISDIR(st.st_mode)) {
        fail("not a directory: %s", path);
    }
    int64_t id = covering(path, true);
    if (id && !opt.fresh && !running()) {
        sqlite3_stmt *age = prepare("SELECT updated FROM roots WHERE id=?");
        sqlite3_bind_int64(age, 1, id);
        if (step(age) && time(NULL) - SQLINT(age, 0) > 30) {
            opt.fresh = true;
        }
        sqlite3_finalize(age);
    }
    if (!id || opt.fresh) {
        id = refresh(path, true, false, -1);
    }
    start_daemon();
    g_autofree char *root = root_path(id);
    if (!root) {
        fail("index was removed");
    }
    g_autoptr(GPtrArray) rows = g_ptr_array_new_with_free_func(free_row);
    g_autoptr(GHashTable) dirs = g_hash_table_new(g_str_hash, g_str_equal);
    g_autoptr(GHashTable) links = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, NULL);
    int64_t total = opt.apparent ? 0 : st.st_blocks * 512LL;
    unsigned count = 0;
    g_autoptr(GPtrArray) list = segments(id);
    g_autoptr(GHashTable) shadow = g_hash_table_new(g_str_hash, g_str_equal);
    const char *scope = opt.everywhere ? root : path;
    size_t skip = strlen(scope) + (eq(scope, "/") ? 0 : 1);
    g_autofree char *prefix = g_build_filename(scope, "/", NULL);
    each (k, list) {
        Segment *seg = g_ptr_array_index(list, k);
        unsigned lo = eq(scope, root) ? 0 : lower_bound(seg, prefix);
        unsigned hi = seg->count;
        if (!eq(scope, root)) {
            g_autofree char *end = g_strconcat(scope, "0", NULL);
            hi = lower_bound(seg, end);
        }
        if (opt.cmd == FIND) {
            count += find_range(&f, seg, strlen(root) + (!eq(root, "/")), lo, hi, k ? shadow : NULL,
                                rows);
            if (k + 1 < list->len) {
                for (unsigned j = lo; j < hi; j++) {
                    g_hash_table_add(shadow, (void *)doc_path(seg, j));
                }
            }
            continue;
        }
        if (list->len == 1 && seg->groups && eq(scope, root) && opt.depth <= 1) {
            for (unsigned j = 0; j < seg->groups; j++) {
                const Usage *g = seg->usage + j;
                if (g->first >= seg->count) {
                    fail("invalid usage summary");
                }
                const char *rel = doc_path(seg, g->first) + skip;
                int64_t size = opt.apparent ? g->apparent : g->alloc;
                accumulate(rows, dirs, rel, seg->docs[g->first].kind == 'd', size);
                count += g->count;
                total += size;
            }
            continue;
        }
        Row *last = NULL;
        size_t last_len = 0;
        for (unsigned j = lo; j < hi; j++) {
            const Doc *d = seg->docs + j;
            const char *file = doc_path(seg, j);
            if (k && g_hash_table_contains(shadow, file)) {
                continue;
            }
            if (k + 1 < list->len) {
                g_hash_table_add(shadow, (void *)file);
            }
            char kind = d->kind;
            if (!kind) {
                continue;
            }
            const char *rel = file + skip;
            if (kind != 'd' && d->ino &&
                !g_hash_table_add(links, g_strdup_printf("%" PRIu64 ":%" PRIu64, d->dev, d->ino))) {
                continue;
            }
            int64_t size = opt.apparent ? (kind == 'd' ? 0 : d->size) : d->alloc;
            total += size;
            if (opt.depth <= 1 && last && !strncmp(last->path, rel, last_len) &&
                rel[last_len] == '/') {
                last->size += size;
            } else {
                unsigned before = rows->len;
                accumulate(rows, dirs, rel, kind == 'd', size);
                if (opt.depth <= 1 && rows->len > before) {
                    last = g_ptr_array_index(rows, rows->len - 1);
                    last_len = strlen(last->path);
                }
            }
            count++;
        }
    }
    g_free(f.literal);
    g_free(f.fold);
    g_ptr_array_unref(f.words);
    if (opt.count) {
        printf("%u\n", count);
    } else {
        if (opt.cmd == DU || opt.sort || list->len > 1) {
            g_ptr_array_sort(rows, compare);
        }
        for (unsigned i = 0; i < rows->len && i < opt.limit; i++) {
            show(g_ptr_array_index(rows, opt.reverse ? rows->len - 1 - i : i));
        }
        if (opt.cmd == DU) {
            g_autofree char *sum = human(total);
            printf("%8s  total (%u entries)\n", sum, count);
        }
    }
    if (opt.stats) {
        fprintf(stderr, "hits %u\ntotal %.2f ms\n", count,
                (g_get_monotonic_time() - start) / 1000.);
    }
    return opt.cmd == DU || count ? 0 : 1;
}
