#include "match.h"
#include <inttypes.h>

// Use the same matcher as the CLI. Check line numbers against rg outside
// the timing loop, so subprocess startup is never part of the measurement.
static bool batch;

static GArray *measure(Matcher *m, const GArray *subjects) {
    GArray *numbers = g_array_sized_new(false, false, sizeof(unsigned), subjects->len);
    unsigned *ids = (unsigned *)numbers->data;
    unsigned count = 0;
    if (batch) {
        count = rx_select(m->scratch, (const RxLine *)subjects->data, subjects->len, ids);
    } else {
        for (unsigned i = 0; i < subjects->len; i++) {
            RxLine line = g_array_index(subjects, RxLine, i);
            if (rx_test(m->scratch, line.data, line.len)) {
                ids[count++] = i + 1;
            }
        }
    }
    g_array_set_size(numbers, count);
    return numbers;
}

static void check(const char *file, char *pattern, GArray *numbers) {
    g_autofree char *out = NULL;
    int status;
    g_autofree char *absolute = g_canonicalize_filename(file, NULL);
    char *args[] = {"rg", "--no-config", "-anI",  "--no-heading", "--color", "never", "-r",
                    "",   "-e",          pattern, absolute,       NULL};
    if (!g_spawn_sync(NULL, args, NULL, G_SPAWN_SEARCH_PATH, NULL, NULL, &out, NULL, &status,
                      NULL) ||
        (!g_spawn_check_wait_status(status, NULL) && status != 256)) {
        fail("rg failed on %s", pattern);
    }
    const char *line = out;
    for (unsigned j = 0; j < numbers->len; j++) {
        if (!*line || g_ascii_strtoull(line, NULL, 10) != g_array_index(numbers, unsigned, j)) {
            fail("different line numbers for %s", pattern);
        }
        line = strchr(line, '\n');
        if (!line) {
            fail("unexpected rg output");
        }
        line++;
    }
    if (*line) {
        fail("missing results for %s", pattern);
    }
}

static int compare(const void *a, const void *b) {
    int64_t x = *(const int64_t *)a, y = *(const int64_t *)b;
    return (x > y) - (x < y);
}

int main(int argc, char **argv) {
    if (argc > 1 && eq(argv[1], "--batch")) {
        batch = true;
        argc--;
        argv++;
    }
    if (argc < 2 || argc > 4) {
        fail("usage: matcher-bench [--batch] FILE [PATTERNS.txt] [odd number of runs]");
    }
    int runs = argc == 4 ? atoi(argv[3]) : 7;
    if (runs < 1 || runs > 999 || runs % 2 == 0) {
        fail("expected an odd number of runs in 1..999");
    }
    g_autofree int64_t *times = g_new(int64_t, runs);
    g_autofree char *data = NULL, *patterns = NULL;
    size_t len;
    if (!g_file_get_contents(argv[1], &data, &len, NULL) || memchr(data, 0, len)) {
        fail("expected a text corpus");
    }
    if (!g_file_get_contents(argc > 2 ? argv[2] : "tools/matcher-bench/cases.txt", &patterns, NULL,
                             NULL)) {
        fail("cannot load patterns");
    }
    // Use the same pre-split lines as the original Rust harness.
    g_autoptr(GArray) subjects = g_array_new(false, false, sizeof(RxLine));
    for (size_t pos = 0; pos < len;) {
        const char *nl = memchr(data + pos, '\n', len - pos);
        RxLine line = {data + pos, (size_t)((nl ? nl : data + len) - (data + pos))};
        g_array_append_val(subjects, line);
        pos += line.len + 1;
    }
    g_auto(GStrv) lines = g_strsplit(patterns, "\n", -1);
    opt.patterns = g_ptr_array_new();
    puts("pattern\thits\tmedian_ms");
    for (char **p = lines; *p; p++) {
        if (!**p) {
            continue;
        }
        g_ptr_array_add(opt.patterns, *p);
        Matcher m = compile();
        if (!m.rx || !eq(m.pattern, *p)) {
            fail("pattern did not compile natively: %s", *p);
        }
        g_autoptr(GArray) expected = measure(&m, subjects);
        check(argv[1], *p, expected);
        for (int i = 0; i < runs; i++) {
            int64_t start = g_get_monotonic_time();
            g_autoptr(GArray) hits = measure(&m, subjects);
            times[i] = g_get_monotonic_time() - start;
            if (hits->len != expected->len ||
                (hits->len && memcmp(hits->data, expected->data, hits->len * sizeof(unsigned)))) {
                fail("inconsistent result");
            }
        }
        qsort(times, runs, sizeof(*times), compare);
        printf("%s\t%u\t%.3f\n", *p, expected->len, times[runs / 2] / 1000.);
        free_matcher(&m);
        g_ptr_array_set_size(opt.patterns, 0);
    }
    g_ptr_array_unref(opt.patterns);
    return 0;
}
