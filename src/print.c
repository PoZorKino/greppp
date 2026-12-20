#include "match.h"

typedef struct {
    size_t start, end;
    unsigned first, count, number;
    bool matched, selected, visible;
} Line;

typedef struct {
    const char *name, *data;
    bool filenames, context;
} Output;

static bool printed;

static void prefix(Output *o, unsigned n) {
    char sep = o->context ? '-' : ':';
    if (o->filenames && !opt.heading) {
        printf("%s%s%s%c", opt.color ? "\033[35m" : "", o->name, opt.color ? "\033[0m" : "", sep);
    }
    if (opt.numbers) {
        printf("%s%u%s%c", opt.color ? "\033[32m" : "", n, opt.color ? "\033[0m" : "", sep);
    }
}

static void json_text(const char *str, size_t n) {
    if (!g_utf8_validate(str, n, NULL)) {
        g_autofree char *encoded = g_base64_encode((const guchar *)str, n);
        printf("{\"bytes\":\"%s\"}", encoded);
        return;
    }
    fputs("{\"text\":\"", stdout);
    for (size_t i = 0; i < n; i++) {
        unsigned char c = str[i];
        if (c < 32) {
            printf("\\u%04x", c);
        } else {
            if (c == '"' || c == '\\') {
                putchar('\\');
            }
            putchar(c);
        }
    }
    fputs("\"}", stdout);
}

static void json_region(Output *o, unsigned number, size_t start, size_t end, Match *hits,
                        unsigned count) {
    printf("{\"type\":\"%s\",\"data\":{\"path\":", o->context ? "context" : "match");
    json_text(o->name, strlen(o->name));
    fputs(",\"lines\":", stdout);
    json_text(o->data + start, end - start);
    printf(",\"line_number\":%u,\"absolute_offset\":%zu,\"submatches\":[", number, start);
    for (unsigned i = 0; i < count; i++) {
        if (i) {
            putchar(',');
        }
        fputs("{\"match\":", stdout);
        json_text(o->data + hits[i].start, hits[i].end - hits[i].start);
        printf(",\"start\":%zu,\"end\":%zu}", hits[i].start - start, hits[i].end - start);
    }
    puts("]}}");
}

static void lines_out(Output *o, const char *s, size_t len, unsigned number, bool only) {
    if (!len) {
        prefix(o, number);
        putchar('\n');
        return;
    }
    while (len) {
        const char *nl = memchr(s, '\n', len);
        size_t n = nl ? (size_t)(nl - s) : len;
        if (n || !only) {
            prefix(o, number);
            if (only && opt.color) {
                fputs("\033[1;31m", stdout);
            }
            fwrite(s, 1, n, stdout);
            if (only && opt.color) {
                fputs("\033[0m", stdout);
            }
            putchar('\n');
        }
        number++;
        if (!nl) {
            break;
        }
        s += n + 1;
        len -= n + 1;
    }
}

static void region(Output *o, unsigned number, size_t start, size_t end, Match *hits,
                   unsigned count) {
    if (opt.json) {
        json_region(o, number, start, end, hits, count);
        return;
    }
    if (opt.only && !o->context) {
        for (unsigned i = 0; i < count; i++) {
            Match h = hits[i];
            if (h.replacement) {
                lines_out(o, h.replacement->str, h.replacement->len, number, true);
            } else {
                lines_out(o, o->data + h.start, h.end - h.start, number, true);
            }
        }
        return;
    }
    if (!count || (!opt.replacement && !opt.color)) {
        lines_out(o, o->data + start, end - start, number, false);
        return;
    }
    g_autoptr(GString) result = g_string_new(NULL);
    size_t pos = start;
    for (unsigned i = 0; i < count; i++) {
        Match h = hits[i];
        g_string_append_len(result, o->data + pos, h.start - pos);
        if (opt.color) {
            g_string_append(result, "\033[1;31m");
        }
        if (h.replacement) {
            g_string_append_len(result, h.replacement->str, h.replacement->len);
        } else {
            g_string_append_len(result, o->data + h.start, h.end - h.start);
        }
        if (opt.color) {
            g_string_append(result, "\033[0m");
        }
        pos = h.end;
    }
    g_string_append_len(result, o->data + pos, end - pos);
    lines_out(o, result->str, result->len, number, false);
}

static void clear_match(void *ptr) {
    Match *m = ptr;
    if (m->replacement) {
        g_string_free(m->replacement, true);
    }
}

typedef struct {
    const char *start, *end;
    int64_t count;
    unsigned lines;
    GArray *results;
    GString *saved;
    bool binary_check;
    const char *nul;
} Chunk;

typedef struct {
    Chunk *chunks;
    int fd;
    const char *data;
    const char *end;
    unsigned count;
    int next;
    Matcher matchers[32];
} Split;

enum { READ_BLOCK = 128 * 1024, OVERLAP = 512 };

// Workers normally reuse a small private read buffer. The extra byte
// before a block resolves ownership of its first line. If the final
// line extends beyond the overlap, scan this block from the mapping.
static void scan_chunk(unsigned i, Split *split, Matcher *m, char *buffer) {
    Chunk *chunk = split->chunks + i;
    const char *begin = chunk->start, *end = chunk->end, *limit = split->end;
    size_t width = end - begin;
    if (buffer) {
        size_t extra = MIN((size_t)(limit - end), OVERLAP);
        unsigned before = i != 0;
        size_t size = before + width + extra;
        ssize_t got = pread(split->fd, buffer, size, begin - split->data - before);
        if (got == (ssize_t)size) {
            const char *tail = buffer + before + width;
            if (tail[-1] == '\n' || limit - end <= OVERLAP || memchr(tail, '\n', extra)) {
                begin = buffer + before;
                end = tail;
                limit = tail + extra;
            }
        }
    }
    const char *p = begin;
    if (i && p[-1] != '\n') {
        const char *nl = memchr(p, '\n', end - p);
        if (!nl) {
            return;
        }
        p = nl + 1;
    }
    if (end < limit && end[-1] != '\n') {
        const char *nl = memchr(end, '\n', limit - end);
        end = nl ? nl + 1 : limit;
    }
    if (chunk->binary_check) {
        const char *nul = memchr(p, 0, end - p);
        if (nul) {
            chunk->nul = chunk->start + (nul - begin);
            end = nul;
            while (end > p && end[-1] != '\n') {
                end--;
            }
        }
    }
    if (!opt.count) {
        chunk->results = g_array_new(false, false, sizeof(Line));
    }
    bool numbered = opt.numbers && !opt.count;
    const char *counted = p;
    bool skip = filter_safe(&m->filter, p, end - p);

    while (p < end && chunk->count < opt.limit) {
        bool certain = false;
        if (skip) {
            const char *candidate = candidate_line(&m->filter, p, end - p, NULL, &certain);
            if (!candidate) {
                break;
            }
            p = candidate;
        }
        const char *nl = memchr(p, '\n', end - p);
        size_t n = (nl ? nl : end) - p;
        bool hit = certain || line_matches(m, p, n);
        if (hit != opt.invert) {
            chunk->count++;
            if (!opt.count) {
                if (numbered) {
                    chunk->lines += newlines(counted, p - counted);
                    counted = p;
                }
                size_t offset = p - begin;
                if (begin != chunk->start) {
                    if (!chunk->saved) {
                        chunk->saved = g_string_sized_new(512);
                    }
                    offset = chunk->saved->len;
                    g_string_append_len(chunk->saved, p, n);
                }
                Line line = {.start = offset, .end = offset + n, .number = chunk->lines + 1};
                g_array_append_val(chunk->results, line);
            }
        }
        p = nl ? nl + 1 : end;
    }
    if (numbered) {
        chunk->lines += newlines(counted, end - counted);
    }
}

static void run_chunks(unsigned worker, void *arg) {
    Split *split = arg;
    g_autofree char *buffer = split->fd >= 0 ? g_malloc(READ_BLOCK + OVERLAP + 1) : NULL;
    for (;;) {
        unsigned i = g_atomic_int_add(&split->next, 1);
        if (i >= split->count) {
            break;
        }
        scan_chunk(i, split, &split->matchers[worker], buffer);
    }
}

// Format plain output in batches to avoid taking the stdio lock three
// times for every matching line.
static void append_line(GString *out, unsigned number, const char *text, size_t len) {
    char digits[16];
    char *p = digits + sizeof digits;
    if (opt.numbers) {
        *--p = ':';
        do {
            *--p = '0' + number % 10;
            number /= 10;
        } while (number);
    }
    size_t prefix = digits + sizeof digits - p, old = out->len;
    g_string_set_size(out, old + prefix + len + 1);
    char *dest = out->str + old;
    memcpy(dest, p, prefix);
    memcpy(dest + prefix, text, len);
    dest[prefix + len] = '\n';
}

// Medium inputs can amortize the worker startup cost but are too small
// to divide into many large chunks. Keep temporary space independent of
// file size and preserve input order across successive batches.
bool print_batches(Matcher *m, const char *data, size_t len) {
    enum { CAPACITY = 16384 };

    g_autofree RxLine *lines = g_new(RxLine, CAPACITY);
    g_autofree unsigned *hits = g_new(unsigned, CAPACITY);
    g_autoptr(GString) out = g_string_new(NULL);
    size_t base = 0, total = 0;
    const char *end = data + len;
    while (data < end) {
        unsigned n = 0;
        while (n < CAPACITY && data < end) {
            const char *nl = memchr(data, '\n', end - data);
            lines[n++] = (RxLine){data, (size_t)((nl ? nl : end) - data)};
            data = nl ? nl + 1 : end;
        }
        unsigned count = rx_select(m->scratch, lines, n, hits);
        total += count;
        if (!opt.count) {
            for (unsigned i = 0; i < count; i++) {
                RxLine line = lines[hits[i] - 1];
                append_line(out, base + hits[i], line.data, line.len);
                if (out->len >= 65536) {
                    fwrite(out->str, 1, out->len, stdout);
                    g_string_truncate(out, 0);
                }
            }
        }
        base += n;
    }
    if (out->len) {
        fwrite(out->str, 1, out->len, stdout);
    }
    if (opt.count && total) {
        printf("%zu\n", total);
    }
    return total != 0;
}

bool print_large(Matcher *m, const char *data, size_t len, bool binary_check, int fd) {
    // Leave enough independent work for uneven match densities and CPUs.
    unsigned jobs = workers() * 4;
    if (len > 512u * 1024 * 1024) {
        fd = -1;
    }
    size_t width = fd >= 0 ? READ_BLOCK : MAX(256 * 1024, len / jobs + (len % jobs != 0));
    unsigned n = 0;
    g_autofree Chunk *chunks = g_new0(Chunk, 1 + (len - 1) / width);
    for (size_t pos = 0; pos < len;) {
        const char *end = data + pos + MIN(width, len - pos);
        chunks[n++] = (Chunk){.start = data + pos, .end = end, .binary_check = binary_check};
        pos = end - data;
    }
    Split split = {.fd = fd, .data = data, .chunks = chunks, .end = data + len, .count = n};
    unsigned threads = MIN(workers(), n);
    for (unsigned i = 0; i < threads; i++) {
        split.matchers[i] = worker_matcher(m);
    }
    parallel_for(threads, run_chunks, &split);
    for (unsigned i = 0; i < threads; i++) {
        free_worker(&split.matchers[i]);
    }
    int64_t count = 0;
    unsigned base = 0;
    g_autoptr(GString) out = g_string_new(NULL);
    bool stopped = false;
    for (unsigned i = 0; i < n; i++) {
        Chunk *c = chunks + i;
        if (c->nul && c->nul - data < 65536) {
            stopped = true;
        }
        if (!stopped) {
            count += c->count;
            if (c->results) {
                for (unsigned j = 0; j < c->results->len; j++) {
                    Line l = g_array_index(c->results, Line, j);
                    const char *bytes = c->saved ? c->saved->str : c->start;
                    append_line(out, base + l.number, bytes + l.start, l.end - l.start);
                    if (out->len >= 65536) {
                        fwrite(out->str, 1, out->len, stdout);
                        g_string_truncate(out, 0);
                    }
                }
            }
            base += c->lines;
        }
        if (c->nul) {
            stopped = true;
        }
        if (c->results) {
            g_array_unref(c->results);
            if (c->saved) {
                g_string_free(c->saved, true);
            }
        }
    }
    if (out->len) {
        fwrite(out->str, 1, out->len, stdout);
    }
    if (count && opt.count) {
        printf("%lld\n", (long long)count);
    }
    return count != 0;
}

bool print_matches(Matcher *m, const char *name, const char *data, size_t len, bool filenames) {
    if (!len || !opt.limit) {
        return false;
    }
    g_autoptr(GArray) hits = g_array_new(false, false, sizeof(Match));
    g_array_set_clear_func(hits, clear_match);
    g_autoptr(GArray) rows = g_array_new(false, false, sizeof(Line));
    bool simple = opt.quiet || opt.files_only || opt.count || opt.invert ||
                  (!opt.json && !opt.only && !opt.replacement && !opt.color);
    if (m->across) {
        matches(m, hits, data, len, 0, false);
        if (!opt.invert && opt.limit < hits->len) {
            // Only the first limit matches can select lines. Keep other
            // spans on the last selected line for -o and highlighting,
            // without letting a later match extend into another line.
            unsigned keep = opt.limit;
            size_t last = g_array_index(hits, Match, keep - 1).end;
            if (!last || data[last - 1] != '\n') {
                const char *nl = memchr(data + last, '\n', len - last);
                size_t boundary = nl ? (size_t)(nl - data) : len;
                while (keep < hits->len && g_array_index(hits, Match, keep).end <= boundary) {
                    keep++;
                }
            }
            g_array_set_size(hits, keep);
        }
    }
    bool skip = !opt.before && !opt.after && filter_safe(&m->filter, data, len);
    unsigned number = 0;
    unsigned next = 0;
    size_t through = 0;
    int64_t count = 0;
    for (size_t start = 0; start < len;) {
        bool certain = false;
        if (skip) {
            const char *candidate =
                candidate_line(&m->filter, data + start, len - start,
                               (opt.numbers || opt.json) ? &number : NULL, &certain);
            if (!candidate) {
                break;
            }
            start = candidate - data;
        }
        const char *nl = memchr(data + start, '\n', len - start);
        size_t end = nl ? (size_t)(nl - data) + 1 : len;
        Line line = {.start = start, .end = end, .first = next, .number = ++number};
        if (!m->across) {
            size_t n = end - start - (nl != NULL);
            if (simple) {
                if (certain || line_matches(m, data + start, n)) {
                    Match selected = {.start = start, .end = start + n};
                    g_array_append_val(hits, selected);
                }
            } else {
                matches(m, hits, data + start, n, start, false);
            }
        }
        while (next < hits->len) {
            Match h = g_array_index(hits, Match, next);
            if (h.start >= end && !(h.start == end && !nl)) {
                break;
            }
            through = MAX(through, h.end);
            next++;
        }
        line.count = next - line.first;
        line.matched = line.count || through > start;
        // A zero-width match at EOF selects the last line but has no printable span.
        if (!nl && line.count && g_array_index(hits, Match, next - 1).start == end) {
            line.count--;
        }
        bool continuation = m->across && start && line.first &&
                            g_array_index(rows, Line, rows->len - 1).selected &&
                            g_array_index(hits, Match, line.first - 1).end > start;
        if ((line.matched != opt.invert) && (count < opt.limit || continuation)) {
            line.selected = true;
            if (opt.quiet) {
                return true;
            }
            if (opt.files_only) {
                puts(name);
                return true;
            }
            if (m->across && !opt.invert) {
                count += line.count;
            } else {
                count++;
            }
        }
        if (!m->across && (opt.count || opt.files_only || opt.quiet)) {
            if (count >= opt.limit) {
                break;
            }
            g_array_set_size(hits, 0);
            next = 0;
        } else {
            g_array_append_val(rows, line);
        }
        start = end;
    }
    if (!count) {
        return false;
    }
    // Prepare a complete file outside the stdout lock. One write keeps
    // matches together even when several workers finish simultaneously.
    if (!opt.count && !opt.before && !opt.after && !opt.heading && !opt.color && !opt.only &&
        !opt.json && !opt.replacement && !m->across && len <= (1 << 20) && rows->len <= 4096) {
        g_autoptr(GString) out = g_string_new(NULL);
        for (unsigned i = 0; i < rows->len; i++) {
            Line l = g_array_index(rows, Line, i);
            if (!l.selected) {
                continue;
            }
            if (filenames) {
                g_string_append(out, name);
                g_string_append_c(out, ':');
            }
            size_t end = l.end;
            if (end > l.start && data[end - 1] == '\n') {
                end--;
            }
            append_line(out, l.number, data + l.start, end - l.start);
        }
        fwrite(out->str, 1, out->len, stdout);
        return true;
    }
    flockfile(stdout);
    if (opt.count) {
        if (filenames) {
            printf("%s:", name);
        }
        printf("%lld\n", (long long)MIN(count, opt.limit));
        funlockfile(stdout);
        return true;
    }
    bool context = opt.before || opt.after;
    if (printed && !opt.json) {
        if (opt.heading) {
            putchar('\n');
        } else if (context) {
            puts("--");
        }
    }
    printed = true;
    if (opt.heading && filenames && !opt.json) {
        printf("%s%s%s\n", opt.color ? "\033[35m" : "", name, opt.color ? "\033[0m" : "");
    }
    Line *lines = (Line *)rows->data;
    unsigned marked = 0;
    for (unsigned i = 0; i < rows->len; i++) {
        if (!lines[i].selected) {
            continue;
        }
        unsigned from = i - MIN(i, opt.before), to = i + 1 + MIN(rows->len - i - 1, opt.after);
        for (unsigned j = MAX(from, marked); j < to; j++) {
            lines[j].visible = true;
        }
        marked = to;
    }
    Output o = {name, data, filenames, false};
    unsigned prev = 0;
    for (unsigned i = 0; i < rows->len; i++) {
        Line l = lines[i];
        if (!l.visible) {
            continue;
        }
        if (context && prev && prev < i && !opt.json) {
            puts("--");
        }
        o.context = !l.selected;
        unsigned n = l.selected && !opt.invert ? l.count : 0;
        Match *span = n ? &g_array_index(hits, Match, l.first) : NULL;
        size_t end = l.end;
        if (m->across && n && !opt.only) {
            while (i + 1 < rows->len && lines[i + 1].selected &&
                   (span[n - 1].end > end || opt.replacement)) {
                i++;
                n += lines[i].count;
                end = lines[i].end;
            }
        }
        region(&o, l.number, l.start, end, span, n);
        prev = i + 1;
    }
    funlockfile(stdout);
    return true;
}
