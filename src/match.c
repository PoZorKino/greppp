#include "match.h"

static GString *expression(bool fixed) {
    GString *pat = g_string_new(opt.word ? "(?<!\\w)(?:" : "");
    each (i, opt.patterns) {
        if (i) {
            g_string_append_c(pat, '|');
        }
        const char *p = item(opt.patterns, i);
        if (fixed) {
            g_autofree char *lit = g_regex_escape_string(p, -1);
            g_string_append(pat, lit);
        } else {
            g_string_append(pat, p);
        }
    }
    if (opt.word) {
        g_string_append(pat, ")(?!\\w)");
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

static pcre2_code *compile_pattern(const char *pattern, uint32_t flags, int *err, size_t *offset) {
    pcre2_compile_context *context = pcre2_compile_context_create(NULL);
    if (!context) {
        fail("out of memory");
    }
#ifdef PCRE2_EXTRA_ASCII_POSIX
    if (!opt.pcre) {
        pcre2_set_compile_extra_options(context, PCRE2_EXTRA_ASCII_POSIX);
    }
#endif
    pcre2_code *code =
        pcre2_compile((PCRE2_SPTR)pattern, PCRE2_ZERO_TERMINATED, flags, err, offset, context);
    pcre2_compile_context_free(context);
    return code;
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
    for (;;) {
        g_autoptr(GString) pat = expression(fixed);
        const char *p = pat->str;
        m.bytes = !fixed && g_str_has_prefix(p, "(?-u)");
        if (m.bytes) {
            p += 5;
        }
        m.across = needs_buffer(p, fixed);
        uint32_t flags = m.bytes ? 0 : PCRE2_UTF | PCRE2_UCP | PCRE2_MATCH_INVALID_UTF;
        if (opt.icase || opt.smart) {
            flags |= PCRE2_CASELESS;
        }
        if (m.across) {
            flags |= PCRE2_MULTILINE;
        }
        int error;
        size_t offset;
        m.code = compile_pattern(p, flags, &error, &offset);
        if (m.code) {
            m.pattern = g_strdup(p);
            m.flags = flags;
            break;
        }
        if (fixed || opt.pcre || opt.cmd == REPLACE) {
            unsigned char msg[256];
            pcre2_get_error_message(error, msg, sizeof(msg));
            fail("regex at byte %zu: %s", offset, msg);
        }
        fprintf(stderr, "gpp: not a valid regex, searching it as plain text (-F)\n");
        fixed = true;
    }
    m.literals.alternatives = plan(fixed, &m.literals.required);
    if (!m.across) {
        m.filter = make_filter(m.literals.alternatives, m.flags & PCRE2_CASELESS);
        if (m.literals.required && strlen(m.literals.required) >= m.filter.len) {
            char *other[] = {m.literals.required, NULL};
            m.filter = make_filter(other, m.flags & PCRE2_CASELESS);
        }
        if (m.filter.text && eq(m.pattern, m.filter.text)) {
            m.filter.exact = true;
        } else if (m.filter.text && !m.filter.folded && m.literals.alternatives[1] &&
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
    if (!m.across && !m.filter.len && !fixed && !opt.invert && !(m.flags & PCRE2_CASELESS)) {
        m.filter = range_filter(m.pattern);
    }
    if (!m.across && !m.filter.len && !opt.invert) {
        uint32_t type = 0, c = 0;
        pcre2_pattern_info(m.code, PCRE2_INFO_LASTCODETYPE, &type);
        pcre2_pattern_info(m.code, PCRE2_INFO_LASTCODEUNIT, &c);
        if (type == 1 && c && c < 128 && !g_ascii_isalnum(c) && !g_ascii_isspace(c)) {
            m.filter.required = c;
            m.filter.len = 1;
        }
    }
    pcre2_jit_compile(m.code, PCRE2_JIT_COMPLETE);
    return worker_matcher(&m);
}

// Only the compiled code and pattern are shared between workers.
Matcher worker_matcher(const Matcher *source) {
    Matcher m = *source;
    m.data = pcre2_match_data_create_from_pattern(m.code, NULL);
    m.context = NULL;
    m.stack = NULL;
    if (!m.data) {
        fail("out of memory");
    }
    return m;
}

void free_worker(Matcher *m) {
    pcre2_jit_stack_free(m->stack);
    pcre2_match_context_free(m->context);
    pcre2_match_data_free(m->data);
}

void free_matcher(Matcher *m) {
    free_worker(m);
    pcre2_code_free(m->code);
    g_strfreev(m->literals.alternatives);
    g_free(m->filter.choices);
    g_free(m->literals.required);
    g_free(m->pattern);
}

// DFA mode can prove a negative without exploring exponentially many
// backtracking paths. It cannot supply ordered captures for a positive hit.
static bool rejects(Matcher *m, const char *data, size_t len, size_t pos) {
    if (!m->bytes && !g_utf8_validate(data, len, NULL)) {
        return false;
    }
    // Nested repetitions can exhaust even the DFA workspace. For a simple
    // mandatory trailing class, first check just that class at the line end.
    const char *tail = strrchr(m->pattern, '[');
    if (tail && g_str_has_suffix(tail, "]$") && !strpbrk(m->pattern, "\\|?*") &&
        !strstr(m->pattern, "(*") && !m->across && !(m->flags & PCRE2_CASELESS) &&
        g_str_is_ascii(tail) && strchr(tail, ']') == tail + strlen(tail) - 2 &&
        !strpbrk(tail, "^:-") && len && data[len - 1] != '\n' && data[len - 1] &&
        !memchr(tail + 1, data[len - 1], strlen(tail) - 3)) {
        return true;
    }
    int err;
    size_t offset;
    pcre2_code *dfa =
        compile_pattern(m->pattern, m->flags & ~PCRE2_MATCH_INVALID_UTF, &err, &offset);
    if (!dfa) {
        return false;
    }
    int workspace[4096];
    int rc = pcre2_dfa_match(dfa, (PCRE2_SPTR)data, len, pos, PCRE2_DFA_SHORTEST, m->data, NULL,
                             workspace, G_N_ELEMENTS(workspace));
    pcre2_code_free(dfa);
    return rc == PCRE2_ERROR_NOMATCH;
}

static GString *expand(Matcher *m, const char *data, size_t *ov) {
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
            i = pcre2_substring_number_from_name(m->code, (PCRE2_SPTR)key);
        }
        if (i >= 0 && i < pcre2_get_ovector_count(m->data) && ov[i * 2] != PCRE2_UNSET) {
            g_string_append_len(out, data + ov[i * 2], ov[i * 2 + 1] - ov[i * 2]);
        }
    }
    return out;
}

void matches(Matcher *m, GArray *hits, const char *data, size_t len, size_t offset, bool first) {
    size_t pos = 0, last = SIZE_MAX;
    while (pos <= len) {
        int rc = pcre2_match(m->code, (PCRE2_SPTR)data, len, pos, 0, m->data, m->context);
        if (rc == PCRE2_ERROR_JIT_STACKLIMIT && !m->stack) {
            m->context = pcre2_match_context_create(NULL);
            m->stack = pcre2_jit_stack_create(32768, 128 << 20, NULL);
            if (!m->context || !m->stack) {
                fail("out of memory");
            }
            pcre2_jit_stack_assign(m->context, NULL, m->stack);
            continue;
        }
        if (rc == PCRE2_ERROR_NOMATCH) {
            break;
        }
        if ((rc == PCRE2_ERROR_JIT_STACKLIMIT || rc == PCRE2_ERROR_MATCHLIMIT) &&
            rejects(m, data, len, pos)) {
            break;
        }
        if (rc < 0) {
            fail("PCRE2 matching failed (%d)", rc);
        }
        size_t *ov = pcre2_get_ovector_pointer(m->data);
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
