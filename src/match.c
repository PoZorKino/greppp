#include "match.h"

static GString *expression(bool fixed) {
    GString *pat = g_string_new(NULL);
    each (i, opt.patterns) {
        if (i) {
            g_string_append_c(pat, '|');
        }
        const char *p = item(opt.patterns, i);
        if (fixed) {
            g_autofree char *lit = rx_escape(p);
            g_string_append(pat, lit);
        } else {
            g_string_append(pat, p);
        }
    }
    return pat;
}

// Only use a prefix that is mandatory on every path through the expression.
static char *prefix(const char *p, bool fixed, char **required) {
    if (!g_str_is_ascii(p)) {
        return NULL;
    }
    if (fixed) {
        return strlen(p) >= 3 ? g_strdup(p) : NULL;
    }
    // A leading anchor or quantified character class leaves the following
    // literal mandatory. Do not skip groups, flags or backreferences.
    while (*p) {
        if (*p == '^') {
            p++;
            continue;
        }
        if (*p == '\\' && p[1] && strchr("bBAzZ", p[1])) {
            p += 2;
            continue;
        }
        if (*p == '\\' && p[1] && strchr("wWdDsS", p[1])) {
            p += 2;
        } else if (*p == '.') {
            p++;
        } else {
            break;
        }
        if (*p && strchr("*+?", *p)) {
            p++;
        }
    }
    GString *out = g_string_new(NULL);
    for (; *p; p++) {
        if (*p == '\\' && p[1] && strchr(".^$*+?()[]{}|\\", p[1])) {
            p++;
        } else if (strchr(".\\^$*+?()[]{}", *p)) {
            if (out->len && strchr("*?{", *p)) {
                g_string_truncate(out, out->len - 1);
            }
            break;
        }
        g_string_append_c(out, *p);
    }
    if (out->len < 3) {
        g_string_free(out, true);
        return NULL;
    }
    // A wildcard between literal runs makes both runs mandatory.
    // Only intersect them for a single expression without alternatives.
    if (required && (*p == '.' || (*p == '\\' && p[1] && strchr("wWdDsS", p[1])))) {
        *required = prefix(p, false, NULL);
    }
    return g_string_free(out, false);
}

static char **plan(bool fixed, char **required) {
    if (opt.invert || opt.pre || opt.encoding) {
        return NULL;
    }
    g_autoptr(GPtrArray) parts = g_ptr_array_new_with_free_func(g_free);
    each (i, opt.patterns) {
        const char *p = item(opt.patterns, i);
        if (!fixed && strstr(p, "(?")) {
            return NULL;
        }
        if (!fixed && strchr(p, '|')) {
            // Only split flat, literal alternatives. A nested or escaped
            // separator is not a disjunction at the top level.
            if (strpbrk(p, "\\()[]{}.*+?^$")) {
                return NULL;
            }
            g_auto(GStrv) branches = g_strsplit(p, "|", -1);
            for (char **q = branches; *q; q++) {
                char *lit = prefix(*q, true, NULL);
                if (!lit) {
                    return NULL;
                }
                g_ptr_array_add(parts, lit);
            }
        } else {
            char *lit = prefix(p, fixed, opt.patterns->len == 1 ? required : NULL);
            if (!lit) {
                return NULL;
            }
            g_ptr_array_add(parts, lit);
        }
    }
    g_ptr_array_add(parts, NULL);
    return (char **)g_ptr_array_free(g_steal_pointer(&parts), false);
}

// Keep the line-counting semantics of -U for expressions known to stay on
// a single line. Unknown escapes and extended constructs need the full input.
static bool needs_buffer(const char *pattern, bool fixed) {
    if (!opt.multi) {
        return false;
    }
    if (opt.cmd == REPLACE || strchr(pattern, '\n')) {
        return true;
    }
    if (fixed) {
        return false;
    }
    for (const char *p = pattern; *p; p++) {
        if (*p == '\\' && p[1]) {
            p++;
            if (g_ascii_isalnum(*p) && !strchr("wdbBShtr", *p)) {
                return true;
            }
        } else if ((*p == '[' && (p[1] == '^' || p[1] == ':')) ||
                   (*p == '(' && p[1] == '?' && p[2] != ':')) {
            return true;
        }
    }
    return false;
}

Matcher compile(void) {
    Matcher m = {0};
    bool fixed = opt.fixed;
    if (!opt.multi) {
        each (i, opt.patterns) {
            bool in_class = false;
            for (const char *p = item(opt.patterns, i); *p; p++) {
                if (!fixed && *p == '[') {
                    in_class = true;
                }
                if (*p == ']') {
                    in_class = false;
                }
                if (!in_class && (*p == '\n' || (!fixed && *p == '\\' && p[1] == 'n'))) {
                    fail("literal newline in pattern, use -U to match across lines");
                }
                if (!fixed && *p == '\\' && p[1]) {
                    p++;
                }
            }
        }
    }
    each (i, opt.patterns) {
        if (upper(item(opt.patterns, i))) {
            opt.smart = false;
        }
    }
    bool fold = opt.icase || opt.smart;
    for (;;) {
        g_autoptr(GString) pat = expression(fixed);
        const char *p = pat->str;
        m.bytes = !fixed && g_str_has_prefix(p, "(?-u)");
        if (m.bytes) {
            p += 5;
        }
        m.across = needs_buffer(p, fixed);
        m.rx = rx_compile(p, fold, m.bytes, opt.word);
        if (m.rx) {
            m.pattern = g_strdup(p);
            break;
        }
        if (fixed || opt.strict_regex || opt.cmd == REPLACE) {
            fail("invalid or unsupported regex: %s", p);
        }
        fprintf(stderr, "gpp: not a valid regex, searching it as plain text (-F)\n");
        fixed = true;
    }
    m.literals.alternatives = plan(fixed, &m.literals.required);
    if (!m.across) {
        m.filter = make_filter(m.literals.alternatives, fold);
        if (m.literals.required && strlen(m.literals.required) >= m.filter.len) {
            char *other[] = {m.literals.required, NULL};
            m.filter = make_filter(other, fold);
        }
        if (m.filter.text && eq(m.pattern, m.filter.text)) {
            m.filter.exact = true;
        } else if (m.literals.required && !fold && !opt.word &&
                   m.filter.text == m.literals.alternatives[0]) {
            g_autofree char *left = rx_escape(m.filter.text);
            g_autofree char *right = rx_escape(m.literals.required);
            g_autofree char *ordered = g_strconcat(left, ".*", right, NULL);
            if (eq(m.pattern, ordered)) {
                m.filter.following = m.literals.required;
            }
        } else if (!opt.word && m.filter.text && !m.filter.folded && m.literals.alternatives[1] &&
                   !strchr(m.pattern, '\n')) {
            g_autofree char *joined = g_strjoinv("|", m.literals.alternatives);
            if (eq(joined, m.pattern)) {
                char **alts = m.literals.alternatives;
                unsigned count = g_strv_length(alts);
                m.filter.choices = g_new0(Branch, count + 1);
                m.filter.tagged = true;
                for (unsigned i = 0; i < count; i++) {
                    Branch *b = &m.filter.choices[i];
                    b->text = alts[i];
                    b->length = strlen(b->text);
                    if (b->length < sizeof b->tag) {
                        m.filter.tagged = false;
                    } else {
                        size_t off = m.filter.suffix ? b->length - sizeof b->tag : 0;
                        memcpy(&b->tag, b->text + off, sizeof b->tag);
                    }
                }
            }
        }
    }
    if (!m.across && !m.filter.len && !fixed && !opt.word && !opt.invert && !fold) {
        m.filter = range_filter(m.pattern);
    }
    if (opt.word) {
        m.filter.exact = false;
    }
    if (!m.across && !m.filter.len && !opt.invert) {
        unsigned c = rx_required(m.rx);
        if (c && c < 128 && !g_ascii_isalnum(c) && !g_ascii_isspace(c)) {
            m.filter.required = c;
            m.filter.len = 1;
        }
    }
    return worker_matcher(&m);
}

// Only the compiled code and pattern are shared between workers.
Matcher worker_matcher(const Matcher *source) {
    Matcher m = *source;
    m.scratch = rx_worker(m.rx);
    return m;
}

void free_worker(Matcher *m) {
    rx_release(m->scratch);
}

void free_matcher(Matcher *m) {
    free_worker(m);
    rx_free(m->rx);
    g_strfreev(m->literals.alternatives);
    g_free(m->filter.choices);
    g_free(m->literals.required);
    g_free(m->pattern);
}

static GString *expand(Matcher *m, const char *data, const size_t *ov) {
    const char *p = opt.replacement;
    if (opt.fixed && opt.cmd == REPLACE) {
        return g_string_new(p);
    }
    GString *out = g_string_new(NULL);
    while (*p) {
        if (*p == '\\' && p[1] && opt.cmd == REPLACE && strchr("nrt\\", p[1])) {
            p++;
            g_string_append_c(out, *p == 'n' ? '\n' : *p == 'r' ? '\r' : *p == 't' ? '\t' : '\\');
            p++;
            continue;
        }
        if (*p != '$' || p[1] == '$') {
            if (*p == '$') {
                p++;
            }
            g_string_append_c(out, *p);
            p++;
            continue;
        }
        const char *start = p + 1;
        bool braces = *start == '{';
        start += braces;
        const char *end = start;
        while (g_ascii_isalnum(*end) || *end == '_') {
            end++;
        }
        if (end == start || (braces && *end != '}')) {
            g_string_append_c(out, '$');
            p++;
            continue;
        }
        p = end + braces;
        g_autofree char *key = g_strndup(start, end - start);
        char *tail;
        int64_t i = g_ascii_strtoll(key, &tail, 10);
        if (*tail) {
            i = rx_group(m->rx, key);
        }
        unsigned groups = rx_groups(m->rx);
        if (i >= 0 && i < groups && ov[i * 2] != SIZE_MAX) {
            g_string_append_len(out, data + ov[i * 2], ov[i * 2 + 1] - ov[i * 2]);
        }
    }
    return out;
}

bool line_matches(Matcher *m, const char *data, size_t len) {
    return rx_test(m->scratch, data, len);
}

void matches(Matcher *m, GArray *hits, const char *data, size_t len, size_t offset, bool first) {
    size_t pos = 0, last = SIZE_MAX;
    while (pos <= len) {
        const size_t *ov = rx_find(m->scratch, data, len, pos);
        if (!ov) {
            break;
        }
        size_t a = ov[0], b = ov[1];
        if (a > b || b > len) {
            fail("invalid match span");
        }
        if (a != b || a != last) {
            Match hit = {offset + a, offset + b,
                         opt.replacement && !first ? expand(m, data, ov) : NULL};
            g_array_append_val(hits, hit);
            if (first) {
                break;
            }
            last = b;
        }
        pos = b;
        if (a == b) {
            pos++;
            while (!m->bytes && pos < len && (data[pos] & 0xc0) == 0x80) {
                pos++;
            }
        }
    }
}
