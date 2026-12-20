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
