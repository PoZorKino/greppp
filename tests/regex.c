#include "regex.h"

// Exercise both executors without the CLI's literal/index shortcuts or
// compatibility fallback. Include short loads, vector seams and invalid UTF-8.
static void compare(const char *pattern, GRand *random, bool word) {
    Rx *rx = rx_compile(pattern, false, false, word);
    if (!rx) {
        g_error("native compilation failed for %s", pattern);
    }
    RxScratch *worker = rx_worker(rx);
    static const char alphabet[] = "aabcAaZ09_ .%:;@,()\t\xc3\xa9\xff";
    for (unsigned n = 0; n <= 100; n++) {
        char *line = g_malloc(n + 1);
        for (unsigned i = 0; i < n; i++) {
            line[i] = alphabet[g_rand_int_range(random, 0, sizeof(alphabet) - 1)];
        }
        if (n >= 8 && n % 2) {
            memcpy(line + n - 8, " aaéπ9 ", 8);
        }
        line[n] = 0;
        bool fast = rx_test(worker, line, n);
        bool ordered = rx_find(worker, line, n, 0) != NULL;
        if (fast != ordered) {
            g_error("disagreement for %s word=%u length=%u input=%s", pattern, word, n, line);
        }
        g_free(line);
    }
    rx_release(worker);
    rx_free(rx);
}

// Compare batches with the ordered VM on the same buffer, then change
// its contents in place to check that no worker retains a previous hit.
static void check_batches(void) {
    enum { N = 8193 };

    g_autofree RxLine *lines = g_new(RxLine, N);
    g_autofree unsigned *hits = g_new(unsigned, N);
    g_autofree char *storage = g_malloc(N * 96);
    static const char *patterns[] = {"abc|πΩx|foo",
                                     "ab",
                                     "(?i)bar|abc|xyz",
                                     "[a-z]{5,10}",
                                     "(?:[a-z]|[a-z][0-9]){2,6}\\b",
                                     "(?:[a-z][0-9]?){4,8}",
                                     "(?i)\\bk[a-z]{1,24}s\\b",
                                     "^.{0,63}$",
                                     "^..{0,70}.$",
                                     "\\{[^{}]{0,80}\\}",
                                     "\\b\\w{4,}\\b",
                                     "\\S+\\s+\\S+\\s+\\S+",
                                     "[ab]+[0-9]+[ab]+",
                                     "\\b\\p{L}+\\s+\\p{L}+\\b",
                                     "\\p{L}{6,12}\\b",
                                     "^[^,]{1,256},[^,]+,",
                                     "\\b(?:\\w+\\s+){2,3}\\w+\\b",
                                     "\\w+@",
                                     "^$",
                                     "(abc)\\1",
                                     "k(?=s)"};
    static const char *values[] = {
        "",
        "abc",
        "πΩx",
        "bAr",
        "Kings",
        "123,word,field",
        "aaaaaaaaaaaaaaa abc def",
        "bbbbbbb_ _abcdef 1234abc abc1234",
        "1234567890 1234567890 1234567890 1234567890 1234567890 deep blue",
        "1234567890 1234567890 1234567890 1234567890 1234567890 abc defg_",
        "ks",
        "a1b2c3d4",
        "abab",
        "a abc d",
        "é",
        "abcabc",
        "@",
        "hi@",
        "foo",
        "xyz"};
    static const char *wide[] = {
        "é",    "π",   "語", "😀", "\xc0\x80", "\xe0\x80\x80", "\xed\xa0\x80", "\xf4\x90\x80\x80",
        "\x80", "\xf0"};
    for (unsigned i = 0; i < G_N_ELEMENTS(patterns); i++) {
        Rx *rx = rx_compile(patterns[i], false, false, false);
        g_assert_nonnull(rx);
        RxScratch *s = rx_worker(rx);
        for (unsigned pass = 0; pass < 3; pass++) {
            char *p = storage;
            unsigned count = pass == 0 ? N : pass == 1 ? 4096 : 513;
            for (unsigned j = 0; j < count; j++) {
                char *start = p;
                if (j % 5) {
                    const char *value = values[(j / 5 + pass) % G_N_ELEMENTS(values)];
                    memcpy(p, value, strlen(value));
                    p += strlen(value);
                } else {
                    *p++ = '{';
                    unsigned pad = (j + pass) % 68;
                    memset(p, 'a', pad);
                    p += pad;
                    const char *value = wide[(j / 5 + pass) % G_N_ELEMENTS(wide)];
                    memcpy(p, value, strlen(value));
                    p += strlen(value);
                    *p++ = '}';
                }
                lines[j] = (RxLine){start, (size_t)(p - start)};
                *p++ = '\n';
            }
            unsigned got = rx_select(s, lines, count, hits), expected = 0;
            for (unsigned j = 0; j < count; j++) {
                if (rx_find(s, lines[j].data, lines[j].len, 0)) {
                    g_assert_cmpuint(expected, <, got);
                    g_assert_cmpuint(hits[expected], ==, j + 1);
                    expected++;
                }
            }
            g_assert_cmpuint(got, ==, expected);
        }
        rx_release(s);
        rx_free(rx);
    }
}

static void check_extended(void) {
    static const struct {
        const char *pattern, *text;
        bool match;
    } cases[] = {
        {"(abc)(?=\\1)", "abcabc", true},
        {"(?=(ab))\\1\\1", "abab", true},
        {"(?=(ab))\\1\\1", "abcd", false},
        {"(?<token>\\w+):\\k<token>", "foo:foo", true},
        {"(?i)(?<s>k)(?P=s)", "kK", true},
        {"(?<=π.)c", "πbc", true},
        {"(?<!π.)c", "πbc", false},
        {"(?<!π.)c", "bc", true},
        {"a(?!bb)", "abb", false},
        {"(?:(?=(a))b|a)\\1", "aa", false},
        {"(?!((a))b)a\\2", "aa", false},
        {"(?>a|ab)c", "abc", false},
        {"a++a", "aaa", false},
        {"(?=a)(a?)*b", "ab", true},
        {"(a|ab)\\1", "abab", true},
    };

    for (unsigned i = 0; i < G_N_ELEMENTS(cases); i++) {
        Rx *rx = rx_compile(cases[i].pattern, false, false, false);
        g_assert_nonnull(rx);
        RxScratch *s = rx_worker(rx);
        g_assert_cmpint(rx_test(s, cases[i].text, strlen(cases[i].text)), ==, cases[i].match);
        rx_release(s);
        rx_free(rx);
    }
    g_assert_null(rx_compile("(?<=a+)b", false, false, false));
    g_assert_null(rx_compile("\\1", false, false, false));
}

int main(int argc, char **argv) {
    check_extended();
    check_batches();
    GRand *random = g_rand_new_with_seed(104729);
    for (int i = 1; i < argc; i++) {
        g_autofree char *patterns = NULL;
        if (!g_file_get_contents(argv[i], &patterns, NULL, NULL)) {
            g_error("cannot read %s", argv[i]);
        }
        g_auto(GStrv) lines = g_strsplit(patterns, "\n", -1);
        for (char **p = lines; *p; p++) {
            if (**p) {
                compare(*p, random, false);
            }
        }
    }
    const char *parts[] = {"",
                           "a",
                           "[a-z]",
                           "[^0-9]",
                           "\\p{L}",
                           "é",
                           "\\w",
                           "\\s",
                           "\\d",
                           "[a-z&&[^b]]",
                           "(a|b)",
                           "(?:ab|a)",
                           "(?:[a-z]9|[0-9]+)",
                           "(?i:aa)",
                           "[a-z--b]",
                           "[abc~~b]"};
    const char *reps[] = {"", "?", "*", "+", "{0,4}", "{2,}", "{3,6}?"};
    const char *edges[] = {"", "\\b", "\\B", "^", "$"};
#define PICK(table) table[g_rand_int_range(random, 0, G_N_ELEMENTS(table))]
    for (unsigned i = 0; i < 800; i++) {
        GString *pattern = g_string_new(PICK(edges));
        for (int j = 0; j < 3; j++) {
            const char *atom = PICK(parts);
            if (!*atom) {
                continue;
            }
            g_string_append(pattern, atom);
            g_string_append(pattern, PICK(reps));
        }
        g_string_append(pattern, PICK(edges));
        compare(pattern->str, random, i % 3 == 0);
        g_string_free(pattern, true);
    }
    g_rand_free(random);

    // The first iteration must leave two letters for the next one.
    Rx *loop = rx_compile("^(a{2,3})+b", false, false, false);
    g_assert_nonnull(loop);
    RxScratch *state = rx_worker(loop);
    g_assert_true(rx_test(state, "aaaab", 5));
    rx_release(state);
    rx_free(loop);

    Rx *rx = rx_compile("(?P<head>[a-z&&[^x]]+?)(x|xx)(?<tail>\\p{L}+)", false, false, false);
    g_assert_nonnull(rx);
    RxScratch *worker = rx_worker(rx);
    const size_t *span = rx_find(worker, "!aaxxé", 7, 0);
    const size_t expected[] = {1, 7, 1, 3, 3, 4, 4, 7};
    g_assert_nonnull(span);
    g_assert_cmpuint(rx_groups(rx), ==, 4);
    g_assert_cmpint(rx_group(rx, "tail"), ==, 3);
    g_assert_cmpmem(span, sizeof expected, expected, sizeof expected);
    rx_release(worker);
    rx_free(rx);
    puts("Native regex checks passed");
}
