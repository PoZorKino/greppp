#include "rx_internal.h"

// Parse into a short-lived tree so counted repeats can share their class
// tables and the compiler can derive necessary conditions before lowering.
typedef enum { SEQUENCE, CHOICE, ATOM, LOOK, REPEAT, CAPTURE, EXTENSION } Kind;
typedef struct Node Node;

struct Node {
    Kind kind;
    CharSet *set;
    Assertion look;
    Op op;
    GPtrArray *children;
    Node *body;
    unsigned group, min, max;
    bool lazy, fold;
};

typedef struct {
    bool fold, multi, dotall, extended, lazy, ascii;
} Flags;

typedef struct {
    Rx *rx;
    const char *p;
    GPtrArray *nodes;
    bool error, reverse, probing;
    unsigned work;
} Parser;

static void free_node(void *p) {
    Node *n = p;
    if (n->children) {
        g_ptr_array_unref(n->children);
    }
    g_free(n);
}

static Node *node(Parser *p, Kind kind) {
    Node *n = g_new0(Node, 1);
    g_ptr_array_add(p->nodes, n);
    n->kind = kind;
    if (kind == SEQUENCE || kind == CHOICE) {
        n->children = g_ptr_array_new();
    }
    if (p->nodes->len > RX_LIMIT) {
        p->error = true;
    }
    return n;
}

static Node *look(Parser *p, Assertion a) {
    Node *n = node(p, LOOK);
    n->look = a;
    if (a >= BOUNDARY) {
        p->rx->boundaries = true;
    }
    return n;
}

static bool eat(Parser *p, char c) {
    if (*p->p != c) {
        return false;
    }
    p->p++;
    return true;
}

static void spaces(Parser *p, Flags f) {
    if (!f.extended) {
        return;
    }
    for (;;) {
        if (g_ascii_isspace(*p->p)) {
            p->p++;
        } else if (eat(p, '#')) {
            p->p += strcspn(p->p, "\n");
        } else {
            break;
        }
    }
}

static unsigned read_char(Parser *p) {
    if (!*p->p) {
        p->error = true;
        return 0;
    }
    if (p->rx->bytes) {
        return (unsigned char)*p->p++;
    }
    unsigned c = g_utf8_get_char(p->p);
    p->p = g_utf8_next_char(p->p);
    return c;
}

static unsigned escape_scalar(Parser *p) {
    if (!eat(p, '\\')) {
        return read_char(p);
    }
    if (!*p->p) {
        p->error = true;
        return 0;
    }
    unsigned c = (unsigned char)*p->p++;
    switch (c) {
    case 'n':
        return '\n';
    case 't':
        return '\t';
    case 'r':
        return '\r';
    case 'a':
        return '\a';
    case 'f':
        return '\f';
    case 'v':
        return '\v';
    case 'x':
    case 'u':
    case 'U': {
        bool brace = eat(p, '{');
        unsigned max = brace ? 8 : c == 'x' ? 2 : c == 'u' ? 4 : 8;
        unsigned i = 0, value = 0;
        while (i < max && g_ascii_isxdigit(*p->p)) {
            value = 16 * value + g_ascii_xdigit_value(*p->p);
            i++;
            p->p++;
        }
        if (!i || (brace ? !eat(p, '}') : i != max) || !g_unichar_validate(value)) {
            p->error = true;
        }
        return value;
    }
    default:
        if (g_ascii_isalnum(c) || c >= 128) {
            p->error = true;
        }
        return c;
    }
}

static void finish(CharSet *s, Flags f) {
    if (f.fold) {
        rx_fold(s, f.ascii);
    } else {
        rx_normalize(s);
    }
}

static CharSet *bracket(Parser *p, Flags f, unsigned depth);

static CharSet *item_set(Parser *p, Flags f, bool in_class, unsigned depth) {
    const char *start = p->p;
    CharSet *s = rx_set(p->rx->sets);
    bool negate = false;
    if (in_class && g_str_has_prefix(start, "[:")) {
        p->p += 2;
        negate = eat(p, '^');
        const char *end = strstr(p->p, ":]");
        if (!end) {
            p->error = true;
            return s;
        }
        g_autofree char *name = g_strndup(p->p, end - p->p);
        if (!rx_property(s, name, true)) {
            p->error = true;
        }
        p->p = end + 2;
    } else if (start[0] == '\\' && start[1] && strchr("sSwWdDpP", start[1])) {
        char kind = g_ascii_tolower(start[1]);
        negate = g_ascii_isupper(start[1]);
        p->p += 2;
        if (kind == 'p') {
            g_autofree char *name = NULL;
            if (eat(p, '{')) {
                if (eat(p, '^')) {
                    negate = !negate;
                }
                const char *end = strchr(p->p, '}');
                if (!end) {
                    p->error = true;
                    return s;
                }
                name = g_strndup(p->p, end - p->p);
                p->p = end + 1;
            } else if (*p->p) {
                name = g_strndup(p->p++, 1);
            }
            if (!name || !rx_property(s, name, false)) {
                p->error = true;
            }
        } else {
            const char *name = kind == 's' ? "space" : kind == 'd' ? "digit" : "word";
            if (!rx_property(s, name, f.ascii)) {
                p->error = true;
            }
        }
    } else if (eat(p, '[')) {
        return bracket(p, f, depth + 1);
    } else if (!in_class && eat(p, '.')) {
        rx_range(s, 0, f.dotall ? RX_MAX : 9);
        if (!f.dotall) {
            rx_range(s, 11, RX_MAX);
        }
    } else {
        unsigned lo = escape_scalar(p), hi = lo;
        if (in_class && p->p[0] == '-' && p->p[1] && p->p[1] != '-' && p->p[1] != ']') {
            p->p++;
            hi = escape_scalar(p);
        }
        if (p->error || lo > hi) {
            p->error = true;
            return s;
        }
        rx_range(s, lo, hi);
    }
    finish(s, f);
    if (negate) {
        rx_negate(s);
    }
    return s;
}

static CharSet *bracket(Parser *p, Flags f, unsigned depth) {
    CharSet *left = NULL, *part = rx_set(p->rx->sets);
    if (depth > 200) {
        p->error = true;
        return part;
    }
    bool invert = eat(p, '^'), first = true;
    char op = 0;
    while (!p->error && *p->p) {
        char c = *p->p;
        if (!first && (c == ']' || (strchr("&~-", c) && p->p[1] == c))) {
            if (left) {
                rx_combine(left, part, op);
            } else {
                left = part;
            }
            if (eat(p, ']')) {
                rx_normalize(left);
                if (invert) {
                    rx_negate(left);
                }
                return left;
            }
            p->p += 2;
            op = c;
            part = rx_set(p->rx->sets);
            first = true;
            continue;
        }
        CharSet *item = item_set(p, f, true, depth);
        rx_union(part, item);
        first = false;
    }
    p->error = true;
    return part;
}

static Node *alternatives(Parser *p, Flags f, unsigned depth);

static unsigned number(Parser *p);

static Node *extension(Parser *p, Op op, Node *body) {
    p->rx->extended = true;
    Node *n = node(p, EXTENSION);
    n->op = op;
    n->body = body;
    return n;
}

static Node *reference(Parser *p, Flags f, char terminator) {
    unsigned group;
    if (terminator) {
        const char *end = strchr(p->p, terminator);
        if (!end) {
            p->error = true;
            return NULL;
        }
        g_autofree char *key = g_strndup(p->p, end - p->p);
        group = rx_group(p->rx, key);
        p->p = end + 1;
    } else {
        group = number(p);
    }
    if (!group || group >= p->rx->slots / 2) {
        p->error = true;
        return NULL;
    }
    Node *n = extension(p, BACKREF, NULL);
    n->group = group;
    n->fold = f.fold;
    return n;
}

static Node *group(Parser *p, Flags *outer, unsigned depth) {
    Flags f = *outer;
    bool capture = true;
    g_autofree char *name = NULL;
    if (eat(p, '?')) {
        if (g_str_has_prefix(p->p, "P=")) {
            p->p += 2;
            return reference(p, f, ')');
        }
        Op op = ACCEPT;
        if (eat(p, '=')) {
            op = AHEAD;
        } else if (eat(p, '!')) {
            op = NOT_AHEAD;
        } else if (eat(p, '>')) {
            op = ATOMIC_GROUP;
        } else if (g_str_has_prefix(p->p, "<=")) {
            p->p += 2;
            op = BEHIND;
        } else if (g_str_has_prefix(p->p, "<!")) {
            p->p += 2;
            op = NOT_BEHIND;
        }
        if (op != ACCEPT) {
            Node *body = alternatives(p, f, depth + 1);
            if (!eat(p, ')')) {
                p->error = true;
            }
            return extension(p, op, body);
        }
        if (g_str_has_prefix(p->p, "P<")) {
            p->p++;
        }
        if (eat(p, '<')) {
            const char *begin = p->p;
            while (g_ascii_isalnum(*p->p) || (*p->p && strchr("_.[]", *p->p))) {
                p->p++;
            }
            if (begin == p->p || g_ascii_isdigit(*begin) || !eat(p, '>')) {
                p->error = true;
                return NULL;
            }
            name = g_strndup(begin, p->p - begin - 1);
            if (g_hash_table_contains(p->rx->names, name)) {
                p->error = true;
                return NULL;
            }
        } else {
            bool on = true, any = false;
            capture = false;
            while (*p->p && *p->p != ':' && *p->p != ')') {
                switch (*p->p++) {
                case '-':
                    on = false;
                    continue;
                case 'i':
                    f.fold = on;
                    break;
                case 'm':
                    f.multi = on;
                    break;
                case 's':
                    f.dotall = on;
                    break;
                case 'U':
                    f.lazy = on;
                    break;
                case 'x':
                    f.extended = on;
                    break;
                case 'u':
                    f.ascii = !on;
                    break;
                default:
                    p->error = true;
                    return NULL;
                }
                any = true;
            }
            if (any && eat(p, ')')) {
                *outer = f;
                return NULL;
            }
            if (!eat(p, ':')) {
                p->error = true;
                return NULL;
            }
        }
    }
    unsigned index = p->rx->slots / 2;
    if (capture) {
        p->rx->slots += 2;
        if (name) {
            g_hash_table_insert(p->rx->names, g_steal_pointer(&name), GUINT_TO_POINTER(index));
        }
    }
    Node *body = alternatives(p, f, depth + 1);
    if (!eat(p, ')')) {
        p->error = true;
    }
    if (!capture) {
        return body;
    }
    Node *n = node(p, CAPTURE);
    n->group = index;
    n->body = body;
    return n;
}

static Node *atom(Parser *p, Flags *f, unsigned depth) {
    if (eat(p, '(')) {
        return group(p, f, depth);
    }
    if (*p->p == '\\' && p->p[1] >= '1' && p->p[1] <= '9') {
        p->p++;
        return reference(p, *f, 0);
    }
    if (g_str_has_prefix(p->p, "\\k<")) {
        p->p += 3;
        return reference(p, *f, '>');
    }
    if (eat(p, '^')) {
        return look(p, f->multi ? BOL : START);
    }
    if (eat(p, '$')) {
        return look(p, f->multi ? EOL : END);
    }
    if (*p->p == '\\' && p->p[1] && strchr("AzbB<>", p->p[1])) {
        char kind = p->p[1];
        p->p += 2;
        if (kind == 'A') {
            return look(p, START);
        }
        if (kind == 'z') {
            return look(p, END);
        }
        if (kind == '<') {
            return look(p, WORD_START);
        }
        if (kind == '>') {
            return look(p, WORD_END);
        }
        if (kind == 'B') {
            return look(p, NONBOUNDARY);
        }
        if (eat(p, '{')) {
            const char *names[] = {"start}", "end}", "start-half}", "end-half}"};
            for (unsigned i = 0; i < G_N_ELEMENTS(names); i++) {
                if (g_str_has_prefix(p->p, names[i])) {
                    p->p += strlen(names[i]);
                    return look(p, WORD_START + i);
                }
            }
            p->error = true;
        }
        return look(p, BOUNDARY);
    }
    if (strchr("*?+", *p->p)) {
        p->error = true;
        return NULL;
    }
    Node *n = node(p, ATOM);
    n->set = item_set(p, *f, false, depth);
    return n;
}

static unsigned number(Parser *p) {
    unsigned n = 0;
    while (g_ascii_isdigit(*p->p)) {
        n = n * 10 + (*p->p++ - '0');
        if (n > RX_LIMIT) {
            p->error = true;
            return 0;
        }
    }
    return n;
}

static Node *repeat(Parser *p, Flags f, Node *body) {
    unsigned min = 0, max = UINT_MAX;
    if (eat(p, '+')) {
        min = 1;
    } else if (eat(p, '?')) {
        max = 1;
    } else if (*p->p == '{' && g_ascii_isdigit(p->p[1])) {
        p->p++;
        min = number(p);
        if (eat(p, ',')) {
            if (g_ascii_isdigit(*p->p)) {
                max = number(p);
            }
        } else {
            max = min;
        }
        if (!eat(p, '}') || max < min) {
            p->error = true;
        }
    } else if (!eat(p, '*')) {
        return body;
    }
    if (body->kind == LOOK) {
        p->error = true;
    }
    Node *n = node(p, REPEAT);
    n->body = body;
    n->min = min;
    n->max = max;
    if (eat(p, '+')) {
        return extension(p, ATOMIC_GROUP, n);
    }
    n->lazy = eat(p, '?') != f.lazy;
    return n;
}

static Node *alternatives(Parser *p, Flags f, unsigned depth) {
    if (depth > 200) {
        p->error = true;
        return NULL;
    }
    Node *choice = node(p, CHOICE);
    do {
        Node *seq = node(p, SEQUENCE);
        spaces(p, f);
        while (!p->error && *p->p && *p->p != ')' && *p->p != '|') {
            Node *a = atom(p, &f, depth);
            spaces(p, f);
            if (a && !p->error) {
                g_ptr_array_add(seq->children, repeat(p, f, a));
            }
            spaces(p, f);
        }
        if (seq->children->len == 1) {
            seq = g_ptr_array_index(seq->children, 0);
        }
        g_ptr_array_add(choice->children, seq);
    } while (!p->error && eat(p, '|'));
    return choice->children->len == 1 ? g_ptr_array_index(choice->children, 0) : choice;
}

// Emit backwards. Each subtree receives its continuation PC, so a branch
// can share the entire remainder of the expression without patch lists.
static unsigned emit(Parser *p, Op op, unsigned next, unsigned arg, const CharSet *set) {
    GArray *code = p->rx->program;
    if (code->len >= RX_LIMIT) {
        p->error = true;
        return 0;
    }
    Inst i = {op, next, arg, set, 0};
    g_array_append_val(code, i);
    return code->len - 1;
}

static unsigned split(Parser *p, bool lazy, unsigned body, unsigned next) {
    return emit(p, SPLIT, lazy ? next : body, lazy ? body : next, NULL);
}

static bool disjoint(const CharSet *a, const CharSet *b) {
    unsigned i = 0, j = 0;
    while (i < a->ranges->len && j < b->ranges->len) {
        Range x = interval(a->ranges, i), y = interval(b->ranges, j);
        if (x.hi < y.lo) {
            i++;
        } else if (y.hi < x.lo) {
            j++;
        } else {
            return false;
        }
    }
    return true;
}

// Boolean probes can skip a whole repetition when the following
// instruction cannot consume any member of the repeated class.
static bool exclusive_follow(Parser *p, CharSet *set, unsigned next, unsigned budget) {
    // A loop edge is unresolved while compiling its body. Treat that
    // continuation as ambiguous, even when its exit is disjoint.
    if (!budget || next == UINT_MAX) {
        return false;
    }
    const Inst *i = &g_array_index(p->rx->program, Inst, next);
    if (i->op == ACCEPT) {
        return true;
    }
    if (i->op == SPLIT) {
        return exclusive_follow(p, set, i->next, budget / 2) &&
               exclusive_follow(p, set, i->arg, budget / 2);
    }
    if (i->op == ASSERT) {
        return p->reverse ? (i->arg == START || i->arg == BOL) : (i->arg == END || i->arg == EOL);
    }
    if (i->op != CHARACTER && i->op != RUN) {
        return false;
    }
    return disjoint(set, i->set) &&
           (i->op == CHARACTER || i->arg || exclusive_follow(p, set, i->next, budget - 1));
}

static bool before_last_word_char(Parser *p, Node *n, unsigned next) {
    if (!n->body->set->word_only || !next) {
        return false;
    }
    const Inst *i = &g_array_index(p->rx->program, Inst, next);
    if (i->op != CHARACTER || !i->set->word_only) {
        return false;
    }
    const Inst *after = &g_array_index(p->rx->program, Inst, i->next);
    return after->op == ASSERT && after->arg == BOUNDARY;
}

static bool deterministic(Parser *p, Node *n, unsigned next) {
    if (n->min == n->max) {
        return true;
    }
    if (n->min && n->body->set->word_only &&
        g_array_index(p->rx->program, Inst, next).op == ASSERT &&
        g_array_index(p->rx->program, Inst, next).arg == BOUNDARY) {
        return true;
    }
    return exclusive_follow(p, n->body->set, next, 32);
}

// Lookbehind starts a forward subprogram a fixed number of scalars back.
static unsigned fixed_width(Node *n) {
    switch (n->kind) {
    case LOOK:
        return 0;
    case ATOM:
        return 1;
    case CAPTURE:
        return fixed_width(n->body);
    case EXTENSION:
        if (n->op == BACKREF) {
            return UINT_MAX;
        }
        return n->op == ATOMIC_GROUP ? fixed_width(n->body) : 0;
    case REPEAT: {
        if (n->min != n->max) {
            return UINT_MAX;
        }
        uint64_t width = (uint64_t)n->min * fixed_width(n->body);
        return width > RX_LIMIT ? UINT_MAX : width;
    }
    case SEQUENCE:
    case CHOICE: {
        unsigned width = 0;
        each (i, n->children) {
            unsigned part = fixed_width(g_ptr_array_index(n->children, i));
            if (part == UINT_MAX) {
                return UINT_MAX;
            }
            if (n->kind == CHOICE) {
                if (i && width != part) {
                    return UINT_MAX;
                }
                width = part;
            } else {
                width += part;
            }
            if (width > RX_LIMIT) {
                return UINT_MAX;
            }
        }
        return width;
    }
    }
    return UINT_MAX;
}

static unsigned lower(Parser *p, Node *n, unsigned next) {
    if (p->error || ++p->work > RX_LIMIT * 4) {
        p->error = true;
        return 0;
    }
    switch (n->kind) {
    case EXTENSION: {
        unsigned width = 0;
        if (n->op == BACKREF) {
            p->rx->needs_buffer = true;
        }
        if (n->op == BEHIND || n->op == NOT_BEHIND) {
            width = fixed_width(n->body);
            if (width == UINT_MAX) {
                p->error = true;
                return 0;
            }
        }
        unsigned arg = n->op == BACKREF ? n->group * 2 : lower(p, n->body, 0);
        unsigned pc = emit(p, n->op, next, arg, NULL);
        if (!p->error) {
            g_array_index(p->rx->program, Inst, pc).limit = n->op == BACKREF ? n->fold : width;
        }
        return pc;
    }
    case ATOM:
        if (ascii_in(n->set, '\n')) {
            p->rx->needs_buffer = true;
        }
        return emit(p, CHARACTER, next, 0, n->set);
    case LOOK:
        if (n->look == START || n->look == END) {
            p->rx->needs_buffer = true;
        }
        return emit(p, ASSERT, next, n->look, NULL);
    case CAPTURE: {
        if (p->probing) {
            return lower(p, n->body, next);
        }
        unsigned close = emit(p, SAVE, next, n->group * 2 + 1, NULL);
        unsigned body = lower(p, n->body, close);
        return emit(p, SAVE, body, n->group * 2, NULL);
    }
    case SEQUENCE:
        for (unsigned i = n->children->len; i && !p->error; i--) {
            next = lower(
                p, g_ptr_array_index(n->children, p->reverse ? n->children->len - i : i - 1), next);
        }
        return next;
    case CHOICE: {
        unsigned first = next;
        for (unsigned i = n->children->len; i && !p->error; i--) {
            unsigned branch = lower(p, g_ptr_array_index(n->children, i - 1), next);
            first = i == n->children->len ? branch : split(p, false, branch, first);
        }
        return first;
    }
    case REPEAT: {
        bool atom = p->probing && n->body->kind == ATOM;
        bool word_tail = atom && before_last_word_char(p, n, next);
        if (atom && (word_tail || deterministic(p, n, next))) {
            unsigned pc = emit(p, word_tail ? WORD_RUN : RUN, next, n->min, n->body->set);
            if (!p->error) {
                g_array_index(p->rx->program, Inst, pc).limit = next ? n->max : n->min;
            }
            return pc;
        }
        unsigned min = n->min;
        if (n->max == UINT_MAX) {
            unsigned loop = split(p, n->lazy, UINT_MAX, next);
            unsigned body = lower(p, n->body, loop);
            if (p->error) {
                return 0;
            }
            if (p->rx->extended) {
                body = emit(p, GUARD, body, p->rx->slots + p->rx->guards++, NULL);
                if (p->error) {
                    return 0;
                }
            }
            Inst *i = &g_array_index(p->rx->program, Inst, loop);
            if (n->lazy) {
                i->arg = body;
            } else {
                i->next = body;
            }
            next = min ? body : loop;
            if (min) {
                min--;
            }
        } else {
            for (unsigned i = min; i < n->max && !p->error; i++) {
                unsigned body = lower(p, n->body, next);
                next = split(p, n->lazy, body, next);
            }
        }
        while (min && !p->error) {
            next = lower(p, n->body, next);
            min--;
        }
        return next;
    }
    }
    return 0;
}

static unsigned minimum(Node *n) {
    switch (n->kind) {
    case ATOM:
        return 1;
    case EXTENSION:
    case LOOK:
        return 0;
    case CAPTURE:
        return minimum(n->body);
    case REPEAT: {
        uint64_t bytes = (uint64_t)n->min * minimum(n->body);
        return MIN(bytes, RX_LIMIT);
    }
    case SEQUENCE:
    case CHOICE: {
        unsigned size = n->kind == CHOICE ? RX_LIMIT : 0;
        each (i, n->children) {
            unsigned m = minimum(g_ptr_array_index(n->children, i));
            size = n->kind == CHOICE ? MIN(size, m) : MIN(RX_LIMIT, size + m);
        }
        return size;
    }
    }
    return 0;
}

static int weight(unsigned c) {
    if (!c) {
        return 0;
    }
    if (g_ascii_isspace(c)) {
        return 1;
    }
    if (c == ',' || c == '@' || c == '#') {
        return 6;
    }
    if (g_ascii_isalnum(c)) {
        return strchr("qxzjk", c) ? 4 : 2;
    }
    return 5;
}

static unsigned required(Node *n) {
    switch (n->kind) {
    case ATOM:
        if (n->set->ranges->len == 1) {
            Range r = interval(n->set->ranges, 0);
            if (r.lo == r.hi && r.hi < 128) {
                return r.lo;
            }
        }
        break;
    case EXTENSION:
    case LOOK:
        break;
    case CAPTURE:
        return required(n->body);
    case REPEAT:
        return n->min ? required(n->body) : 0;
    case CHOICE:
    case SEQUENCE: {
        unsigned best = 0;
        each (i, n->children) {
            unsigned c = required(g_ptr_array_index(n->children, i));
            if (n->kind == CHOICE && i && best != c) {
                return 0;
            }
            if (weight(c) >= weight(best)) {
                best = c;
            }
        }
        return best;
    }
    }
    return 0;
}

unsigned rx_required(const Rx *rx) {
    return rx->required;
}

// Line-local -U searches count matching lines. Only newline-capable
// instructions and whole-input assertions need the complete subject.
bool rx_needs_buffer(const Rx *rx) {
    return rx->needs_buffer;
}

static Node *strip(Node *n) {
    while (n->kind == CAPTURE) {
        n = n->body;
    }
    return n;
}

static unsigned lead(unsigned c, bool bytes) {
    if (bytes) {
        return MIN(c, 255);
    }
    if (c < 128) {
        return c;
    }
    if (c < 2048) {
        return 192 + (c >> 6);
    }
    if (c < 65536) {
        return 224 + (c >> 12);
    }
    return 240 + (c >> 18);
}

// A possible leading byte is a necessary condition, including for ranges
// spanning multiple UTF-8 widths. Full codepoints are checked on a hit.
static void prepare_sets(Rx *rx) {
    unsigned pages = 0;
    each (i, rx->sets) {
        CharSet *s = g_ptr_array_index(rx->sets, i);
        rx_check_word(s);
        if (s->ranges->len >= 8 && pages < 8 && interval(s->ranges, s->ranges->len - 1).hi >= 128) {
            s->bmp = g_new0(uint64_t, 1024);
            pages++;
        }
        for (unsigned j = 0; j < s->ranges->len; j++) {
            Range r = interval(s->ranges, j);
            if (s->bmp && r.lo < 65536) {
                unsigned first = r.lo / 64, last = MIN(r.hi, 65535u) / 64;
                uint64_t left = UINT64_MAX << (r.lo % 64);
                uint64_t right = UINT64_MAX >> (63 - MIN(r.hi, 65535u) % 64);
                if (first == last) {
                    s->bmp[first] |= left & right;
                } else {
                    s->bmp[first] |= left;
                    memset(s->bmp + first + 1, 255, (last - first - 1) * sizeof(uint64_t));
                    s->bmp[last] |= right;
                }
            }
            unsigned lo = lead(r.lo, rx->bytes), hi = lead(r.hi, rx->bytes);
            memset(s->possible + lo, 1, hi - lo + 1);
        }
    }
}

static bool prefix_set(Node *n, ByteSet *a, ByteSet *b) {
    n = strip(n);
    if (n->kind == REPEAT) {
        if (b && strip(n->body)->kind != SEQUENCE) {
            memset(b->possible, 1, 256);
        }
        return n->min && prefix_set(n->body, a, b);
    }
    if (n->kind == CHOICE) {
        each (i, n->children) {
            Node *branch = g_ptr_array_index(n->children, i);
            if (!prefix_set(branch, a, b)) {
                return false;
            }
            if (b && strip(branch)->kind != SEQUENCE) {
                memset(b->possible, 1, 256);
            }
        }
        return true;
    }
    if (n->kind == SEQUENCE) {
        each (i, n->children) {
            Node *child = g_ptr_array_index(n->children, i);
            if (child->kind == LOOK) {
                continue;
            }
            if (!prefix_set(child, a, b)) {
                return false;
            }
            if (b && child->kind == ATOM && i + 1 < n->children->len) {
                if (!prefix_set(g_ptr_array_index(n->children, i + 1), b, NULL)) {
                    memset(b->possible, 1, 256);
                }
            } else if (b) {
                memset(b->possible, 1, 256);
            }
            return true;
        }
        return false;
    }
    if (n->kind != ATOM) {
        return false;
    }
    for (unsigned i = 0; i < 256; i++) {
        a->possible[i] |= n->set->possible[i];
    }
    return true;
}

static unsigned frequency(const ByteSet *set) {
    unsigned score = 0;
    for (unsigned c = 0; c < 256; c++) {
        if (!set->possible[c]) {
            continue;
        }
        if (c >= 128) {
            score += 3;
        } else if (c == ' ') {
            score += 100;
        } else if (g_ascii_islower(c)) {
            score += strchr("jqxz", c)     ? 2
                     : strchr("kwvyfb", c) ? 10
                     : strchr("etaoin", c) ? 35
                                           : 20;
        } else if (g_ascii_isdigit(c)) {
            score += 14;
        } else if (g_ascii_isupper(c)) {
            score += 6;
        } else {
            score += 4;
        }
    }
    return score;
}

static bool repeat_atom(Node *n) {
    return n->kind == REPEAT && n->body->kind == ATOM && n->min > 0;
}

static Node *part(Node *n, unsigned i) {
    return strip(g_ptr_array_index(n->children, i));
}

static bool same_ranges(const CharSet *a, const CharSet *b) {
    return a->ranges->len && a->ranges->len == b->ranges->len &&
           !memcmp(a->ranges->data, b->ranges->data, a->ranges->len * sizeof(Range));
}

static bool encode_prefix(Prefixes *out, Node *branch, unsigned index, unsigned offset,
                          unsigned bit, bool bytes) {
    if (offset >= 3) {
        return true;
    }
    if (branch->kind != SEQUENCE || index >= branch->children->len) {
        return false;
    }
    Node *n = part(branch, index);
    if (n->kind != ATOM) {
        return false;
    }
    unsigned widths = 0, total = 0;
    const GArray *ranges = n->set->ranges;
    for (unsigned j = 0; j < ranges->len; j++) {
        Range r = interval(ranges, j);
        total += r.hi - r.lo + 1;
        if (total > 8 || (bytes && r.hi > 255)) {
            return false;
        }
        for (unsigned c = r.lo; c <= r.hi; c++) {
            char buf[6] = {(char)c};
            unsigned width = bytes ? 1 : g_unichar_to_utf8(c, buf);
            widths |= 1u << width;
            if (!offset) {
                out->first_high[(unsigned char)buf[0] >> 4] |= bit;
            }
            for (unsigned k = 0; k < width && offset + k < 3; k++) {
                out->low[offset + k][buf[k] & 15] |= bit;
            }
        }
    }
    // A folded character can have several encoded widths.
    for (unsigned w = 1; w <= 4; w++) {
        if ((widths & (1u << w)) &&
            !encode_prefix(out, branch, index + 1, offset + w, bit, bytes)) {
            return false;
        }
    }
    return widths != 0;
}

static Prefixes alternatives_mask(Node *choice, bool bytes) {
    Prefixes mask = {0};
    if (choice->kind != CHOICE || choice->children->len > 8) {
        return mask;
    }
    each (i, choice->children) {
        if (!encode_prefix(&mask, part(choice, i), 0, 0, 1u << i, bytes)) {
            return (Prefixes){0};
        }
    }
    mask.enabled = true;
    return mask;
}

static bool token_plan(Tokens *t, Node *n) {
    if (n->kind != SEQUENCE) {
        return false;
    }
    unsigned count = n->children->len;
    Node *start = part(n, 0), *end = part(n, count - 1);
    bool boundary = start->kind == LOOK && start->look == BOUNDARY && end->kind == LOOK &&
                    end->look == BOUNDARY;
    unsigned offset = boundary;
    if (count == 3 && start->kind == CHOICE && end->kind == CHOICE && start->children->len == 2 &&
        end->children->len == 2) {
        Node *open = part(start, 0), *close = part(end, 0);
        Node *left = part(start, 1), *right = part(end, 1), *middle = part(n, 1);
        if (close->kind == ATOM) {
            Node *tmp = right;
            right = close;
            close = tmp;
        }
        if (open->kind == ATOM) {
            Node *tmp = left;
            left = open;
            open = tmp;
        }
        if (open->kind != LOOK || (open->look != START && open->look != BOL) ||
            close->kind != LOOK || (close->look != END && close->look != EOL) ||
            left->kind != ATOM || right->kind != ATOM || !repeat_atom(middle) ||
            !disjoint(left->set, middle->body->set) || !disjoint(right->set, middle->body->set)) {
            return false;
        }
        if (!same_ranges(left->set, right->set)) {
            return false;
        }
        *t = (Tokens){middle->body->set, left->set, middle->min, middle->max, 1, 0, true};
        return true;
    }
    // A+ B+ A+ ... with disjoint classes needs only a count of runs
    // separated by B. No capture boundaries are needed for a boolean test.
    if (!boundary && count >= 3 && count % 2 && repeat_atom(start) && repeat_atom(part(n, 1))) {
        CharSet *a = start->body->set, *b = part(n, 1)->body->set;
        if (!disjoint(a, b)) {
            return false;
        }
        for (unsigned i = 0; i < count; i++) {
            Node *item = part(n, i);
            if (!repeat_atom(item) || item->min != 1 || item->max != UINT_MAX ||
                !same_ranges(item->body->set, i % 2 ? b : a)) {
                return false;
            }
        }
        *t = (Tokens){a, b, 1, UINT_MAX, 1, count / 2, false};
        return true;
    }
    if (count != offset * 2 + 2 && count != offset * 2 + 1) {
        return false;
    }
    Node *first = part(n, offset), *last = part(n, count - offset - 1);
    if (boundary && repeat_atom(first) && first->body->set->word) {
        unsigned min = first->min, max = first->max, step = 1;
        if (first != last) {
            if (min != max || last->kind != REPEAT || !repeat_atom(last->body) ||
                !last->body->body->set->word || last->body->min != last->body->max) {
                return false;
            }
            step = last->body->min;
            min += step * last->min;
            max = last->max == UINT_MAX ? UINT_MAX : max + step * last->max;
        }
        *t = (Tokens){first->body->set, NULL, min, max, step, 0, true};
        return true;
    }
    if (first->kind != REPEAT || !first->min || first->body->kind != SEQUENCE ||
        first->body->children->len != 2 || !repeat_atom(last) || last->min != 1 ||
        last->max != UINT_MAX) {
        return false;
    }
    Node *token = part(first->body, 0), *sep = part(first->body, 1);
    if (!repeat_atom(token) || !repeat_atom(sep) || sep->min != 1 || sep->max != UINT_MAX ||
        !token->body->set->word || !last->body->set->word ||
        !disjoint(token->body->set, sep->body->set)) {
        return false;
    }
    *t =
        (Tokens){token->body->set, sep->body->set, token->min, token->max, 1, first->min, boundary};
    return true;
}

// Compute a conservative mask for the byte before a candidate. UTF-8
// continuations are retained because they need a full scalar check.
static void previous_mask(Probe *probe, Node *seq, unsigned pivot) {
    ByteSet mask = {0};
    for (unsigned i = pivot; i; i--) {
        Node *n = part(seq, i - 1);
        if (n->kind == REPEAT && n->body->kind == ATOM) {
            prefix_set(n->body, &mask, NULL);
            if (!n->min) {
                continue;
            }
        } else if (n->kind == REPEAT && n->body->kind == SEQUENCE && n->body->children->len) {
            Node *suffix = part(n->body, n->body->children->len - 1);
            if (repeat_atom(suffix)) {
                suffix = suffix->body;
            }
            if (suffix->kind != ATOM) {
                return;
            }
            prefix_set(suffix, &mask, NULL);
            if (!n->min) {
                continue;
            }
        } else if (n->kind == ATOM) {
            prefix_set(n, &mask, NULL);
        } else if (n->kind == CHOICE && n->children->len == 2 && part(n, 0)->kind == LOOK &&
                   (part(n, 0)->look == BOL || part(n, 0)->look == START) &&
                   part(n, 1)->kind == ATOM) {
            prefix_set(part(n, 1), &mask, NULL);
        } else if (n->kind == LOOK && n->look == BOUNDARY && i == pivot) {
            for (unsigned c = 0; c < 128; c++) {
                if (probe->a.possible[c] && !rx_word(c)) {
                    return;
                }
                mask.possible[c] = !rx_word(c);
            }
            // A non-ASCII pivot can also be a non-word character.
            Node *right = part(seq, pivot);
            if (probe->a.last >= 128 && !(right->kind == ATOM && right->set->word_only)) {
                return;
            }
        } else {
            return;
        }
        memset(mask.possible + 128, 1, 128);
        rx_mask(&mask);
        probe->previous = mask;
        return;
    }
}

// For a boolean unanchored search an optional prefix or suffix can be
// skipped, and a repeated edge can always use its minimum length. Keep
// the full program intact for spans, captures and fallback execution.
static Node *trim_edges(Parser *p, Node *n) {
    if (n->kind != SEQUENCE || n->children->len < 2) {
        return n;
    }
    unsigned begin = 0, end = n->children->len;
    while (begin < end && part(n, begin)->kind == REPEAT && !part(n, begin)->min) {
        begin++;
    }
    while (begin < end && part(n, end - 1)->kind == REPEAT && !part(n, end - 1)->min) {
        end--;
    }
    if (begin == end) {
        return n;
    }
    Node *first = part(n, begin), *last = part(n, end - 1);
    if (!begin && end == n->children->len && first->kind != REPEAT && last->kind != REPEAT) {
        return n;
    }
    Node *seq = node(p, SEQUENCE);
    for (unsigned i = begin; i < end; i++) {
        Node *item = part(n, i);
        if ((i == begin || i + 1 == end) && item->kind == REPEAT && item->min == 1) {
            item = item->body;
        }
        g_ptr_array_add(seq->children, item);
    }
    return seq;
}

// A repetition of A with an optional disjoint B can be recognized
// with one bit per possible end. For an unanchored boolean query the
// last min units of any accepted run suffice, even with an end boundary.
static bool unit_plan(Probe *probe, Node *n) {
    bool boundary = false;
    if (n->kind == SEQUENCE && n->children->len == 2 && part(n, 1)->kind == LOOK &&
        part(n, 1)->look == BOUNDARY) {
        n = part(n, 0);
        boundary = true;
    }
    if (n->kind != REPEAT || !n->min || n->min > 8) {
        return false;
    }
    Node *body = strip(n->body), *a, *b;
    if (body->kind == CHOICE && body->children->len == 2) {
        a = part(body, 0);
        Node *pair = part(body, 1);
        if (a->kind == SEQUENCE) {
            Node *tmp = a;
            a = pair;
            pair = tmp;
        }
        if (a->kind != ATOM || pair->kind != SEQUENCE || pair->children->len != 2) {
            return false;
        }
        Node *prefix = part(pair, 0);
        if (prefix->kind != ATOM || memcmp(a->set->possible, prefix->set->possible, 256)) {
            return false;
        }
        b = part(pair, 1);
    } else if (body->kind == SEQUENCE && body->children->len == 2) {
        a = part(body, 0);
        Node *opt = part(body, 1);
        if (opt->kind != REPEAT || opt->min || opt->max != 1) {
            return false;
        }
        b = strip(opt->body);
    } else {
        return false;
    }
    if (a->kind != ATOM || b->kind != ATOM || !disjoint(a->set, b->set)) {
        return false;
    }
    if (boundary && (!a->set->word_only || !b->set->word_only)) {
        return false;
    }
    ByteSet first = {0}, second = {0};
    prefix_set(a, &first, NULL);
    prefix_set(b, &second, NULL);
    rx_mask(&first);
    rx_mask(&second);
    if (first.last >= 128 || second.last >= 128 || first.merged || second.merged) {
        return false;
    }
    probe->a = first;
    probe->b = second;
    probe->units = n->min;
    probe->end_word = boundary;
    return true;
}

static unsigned char single(Node *n) {
    if (n->kind != ATOM || n->set->ranges->len != 1) {
        return 0;
    }
    Range r = interval(n->set->ranges, 0);
    return r.lo == r.hi && r.lo < 128 ? r.lo : 0;
}

// Two leading fields with the same delimiter. Their ends are fixed by
// the first two occurrences, so a failed length check cannot backtrack.
static Delimiters leading_fields(Node *n) {
    Node *anchor = part(n, 0), *first = part(n, 1), *second = part(n, 3);
    unsigned char sep = single(part(n, 2));
    if (anchor->kind != LOOK || (anchor->look != START && anchor->look != BOL) || !sep ||
        single(part(n, 4)) != sep || !repeat_atom(first) || !repeat_atom(second) ||
        second->min != 1 || second->max != UINT_MAX) {
        return (Delimiters){0};
    }
    GArray *ranges = first->body->set->ranges;
    if (ranges->len != 2 || interval(ranges, 0).lo != 0 || interval(ranges, 0).hi + 1 != sep ||
        interval(ranges, 1).lo != sep + 1u || interval(ranges, 1).hi != RX_MAX ||
        !same_ranges(first->body->set, second->body->set)) {
        return (Delimiters){0};
    }
    return (Delimiters){
        .open = sep, .close = sep, .min = first->min, .max = first->max, .leading_pair = true};
}

// A simple field has a mandatory opener and closer. An escape or a
// nested opener transfers control to the general matcher.
static Delimiters field_plan(Node *n) {
    Delimiters f = {0};
    if (n->kind == SEQUENCE && n->children->len == 5) {
        return leading_fields(n);
    }
    if (n->kind != SEQUENCE || n->children->len != 3) {
        return f;
    }
    Node *body = part(n, 1);
    if (body->kind != REPEAT) {
        return f;
    }
    Node *inside = strip(body->body);
    unsigned char open = single(part(n, 0)), close = single(part(n, 2));
    if (!open || !close) {
        return f;
    }
    if (inside->kind == CHOICE && inside->children->len == 2) {
        Node *seq = part(inside, 1);
        inside = part(inside, 0);
        if (seq->kind != SEQUENCE || seq->children->len != 2) {
            return f;
        }
        f.escape = single(part(seq, 0));
        if (!f.escape || f.escape == close) {
            return (Delimiters){0};
        }
    }
    if (inside->kind != ATOM || ascii_in(inside->set, close)) {
        return (Delimiters){0};
    }
    for (unsigned c = 0; c < 128; c++) {
        if (c != close && c != open && (!f.escape || c != f.escape) && !ascii_in(inside->set, c)) {
            return (Delimiters){0};
        }
    }
    GArray *ranges = inside->set->ranges;
    if (!ranges->len) {
        return (Delimiters){0};
    }
    Range last = interval(ranges, ranges->len - 1);
    if (last.lo > 128 || last.hi != RX_MAX) {
        return (Delimiters){0};
    }
    f.open = open;
    f.close = close;
    f.min = body->min;
    f.max = body->max;
    return f;
}

// For short ASCII lines, classify all word characters, members of a
// narrower class, and optional separators together. Retain the normal
// probe for Unicode lines and for longer inputs.
static void word_runs(WordRuns *plan, Node *n) {
    unsigned count = n->children->len;
    if (count != 2 && count != 5) {
        return;
    }
    Node *term = part(n, count - 2), *end = part(n, count - 1);
    if (end->kind != LOOK || end->look != BOUNDARY || !repeat_atom(term) ||
        !term->body->set->word_only || term->min > 16) {
        return;
    }
    const CharSet *letters = term->body->set, *separator = NULL;
    if (count == 5) {
        Node *start = part(n, 0), *first = part(n, 1), *sep = part(n, 2);
        if (start->kind != LOOK || start->look != BOUNDARY || !repeat_atom(first) ||
            !repeat_atom(sep) || first->min != 1 || sep->min != 1 || term->min != 1 ||
            first->max != UINT_MAX || sep->max != UINT_MAX || term->max != UINT_MAX ||
            !same_ranges(first->body->set, letters)) {
            return;
        }
        separator = sep->body->set;
    }
    ByteSet classes[3] = {0};
    for (unsigned c = 0; c < 128; c++) {
        classes[0].possible[c] = rx_word(c);
        classes[1].possible[c] = ascii_in(letters, c);
        if (separator && ascii_in(separator, c)) {
            if (rx_word(c)) {
                return;
            }
            classes[2].possible[c] = true;
        }
    }
    for (unsigned i = 0; i < (separator ? 3u : 2u); i++) {
        rx_mask(&classes[i]);
        memcpy(plan->low[i], classes[i].low, 16);
        memcpy(plan->high[i], classes[i].high, 16);
    }
    plan->min = term->min;
    plan->pair = separator != NULL;
}

static void plan_probe(Parser *p, Node *n, bool word) {
    Rx *rx = p->rx;
    prepare_sets(rx);
    n = strip(n);
    Probe *probe = &rx->probe;
    bool seq = n->kind == SEQUENCE;
    unsigned count = seq ? n->children->len : 1;
    if (!count || rx->program->len > RX_LIMIT / 2) {
        return;
    }
    p->probing = true;
    if (!word) {
        probe->field = field_plan(n);
    }
    if (!word && unit_plan(probe, n)) {
        return;
    }
    if (!word && token_plan(&probe->tokens, n)) {
        probe->enabled = true;
        memcpy(probe->a.possible, probe->tokens.token->possible, 128);
        rx_mask(&probe->a);
        if (probe->tokens.separator) {
            memcpy(probe->b.possible, probe->tokens.separator->possible, 128);
            rx_mask(&probe->b);
        }
        return;
    }
    if (!word && seq) {
        word_runs(&probe->words, n);
        n = trim_edges(p, n);
        count = n->children->len;
    }
    Node *first = seq ? g_ptr_array_index(n->children, 0) : n;
    Node *last = seq ? g_ptr_array_index(n->children, count - 1) : n;
    rx->anchored = first->kind == LOOK && (first->look == START || first->look == BOL);
    probe->end = last->kind == LOOK && (last->look == END || last->look == EOL);
    if (rx->anchored || probe->end) {
        if (count >= 2) {
            Node *head = strip(g_ptr_array_index(n->children, 1));
            Node *tail = strip(g_ptr_array_index(n->children, count - 2));
            if (rx->anchored && head->kind == ATOM) {
                probe->head = head->set;
            }
            if (probe->end && tail->kind == ATOM) {
                probe->tail = tail->set;
            }
            if (!word && rx->anchored && probe->end && (count == 3 || count == 5)) {
                Node *middle = strip(g_ptr_array_index(n->children, count / 2));
                if (middle->kind == REPEAT && middle->body->kind == ATOM &&
                    (count == 3 || (probe->head && probe->tail))) {
                    GArray *ranges = middle->body->set->ranges;
                    if ((ranges->len == 1 && !interval(ranges, 0).lo &&
                         interval(ranges, 0).hi == RX_MAX) ||
                        (ranges->len == 2 && !interval(ranges, 0).lo &&
                         interval(ranges, 0).hi == 9 && interval(ranges, 1).lo == 11 &&
                         interval(ranges, 1).hi == RX_MAX)) {
                        probe->span = true;
                        probe->span_min = middle->min;
                        probe->span_max = middle->max;
                    }
                }
            }
        }
        probe->enabled = true;
        if (!probe->end) {
            probe->forward = lower(p, n, word ? emit(p, ASSERT, 0, RIGHT, NULL) : 0);
        } else {
            p->reverse = true;
            unsigned pc = word ? emit(p, ASSERT, 0, LEFT, NULL) : 0;
            pc = lower(p, n, pc);
            probe->backward = word ? emit(p, ASSERT, pc, RIGHT, NULL) : pc;
            p->reverse = false;
        }
        return;
    }
    unsigned best = UINT_MAX, pivot = 0;
    for (unsigned i = 0; i < count; i++) {
        Node *child = seq ? g_ptr_array_index(n->children, i) : n;
        ByteSet a = {0}, b = {0};
        if (!prefix_set(child, &a, &b)) {
            continue;
        }
        if (child->kind == ATOM && i + 1 < count) {
            if (!prefix_set(g_ptr_array_index(n->children, i + 1), &b, NULL)) {
                memset(b.possible, 0, 256);
            }
        }
        unsigned score = frequency(&a);
        if (!score) {
            continue;
        }
        Node *term = strip(child);
        // Dense repeated branches share most of their work. Leave these
        // to the lazy DFA unless another term is more selective.
        if (term->kind == REPEAT && term->body->kind == CHOICE && score >= 350) {
            continue;
        }
        unsigned second = frequency(&b);
        bool pair =
            second && (second < 512 || (term->kind == ATOM && score >= 100 && second < 1800));
        if (pair) {
            score = score * (second + 8);
        } else {
            score *= 1024;
        }
        Prefixes mask = alternatives_mask(term, rx->bytes);
        if (mask.enabled) {
            // Equal leading bytes are cheaper to test with two comparisons.
            if (score < 800 && pair) {
                mask.enabled = false;
            } else {
                score = MIN(score, 300u);
            }
        }
        if (score < best || (score == best && mask.enabled && probe->prefixes.enabled)) {
            probe->prefixes = mask;
            best = score;
            pivot = i;
            probe->a = a;
            probe->b = b;
            probe->pair = pair;
            Node *item = strip(child);
            probe->stride =
                item->kind == REPEAT && item->body->kind == ATOM ? MIN(item->min, 32) : 1;
        }
    }
    if (best == UINT_MAX) {
        return;
    }
    rx_mask(&probe->a);
    if (probe->pair) {
        rx_mask(&probe->b);
        if (probe->a.count == 1 && probe->b.count == 1) {
            probe->prefixes.enabled = false;
        }
    }
    if (pivot) {
        previous_mask(probe, n, pivot);
    }
    probe->enabled = true;

    unsigned left = word ? emit(p, ASSERT, 0, LEFT, NULL) : 0;
    unsigned right = word ? emit(p, ASSERT, 0, RIGHT, NULL) : 0;
    p->reverse = true;
    for (unsigned i = 0; i < pivot; i++) {
        left = lower(p, g_ptr_array_index(n->children, i), left);
    }
    p->reverse = false;
    for (unsigned i = count; i > pivot; i--) {
        Node *child = seq ? g_ptr_array_index(n->children, i - 1) : n;
        right = lower(p, child, right);
    }
    probe->reverse_first = pivot && pivot * 2 < count && !probe->pair;
    probe->backward = left;
    probe->forward = right;
}

char *rx_escape(const char *literal) {
    GString *out = g_string_new(NULL);
    for (const char *p = literal; *p; p++) {
        if (strchr("\\.^$|()[]{}*+?", *p)) {
            g_string_append_c(out, '\\');
        }
        g_string_append_c(out, *p);
    }
    return g_string_free(out, false);
}

Rx *rx_compile(const char *pattern, bool fold, bool bytes, bool word) {
    if (!bytes && !g_utf8_validate(pattern, -1, NULL)) {
        return NULL;
    }
    Rx *rx = g_new0(Rx, 1);
    rx->bytes = bytes;
    rx->slots = 2;
    rx->names = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, NULL);
    rx->program = g_array_new(false, false, sizeof(Inst));
    rx->sets = g_ptr_array_new_with_free_func(rx_set_free);
    g_autoptr(GPtrArray) nodes = g_ptr_array_new_with_free_func(free_node);
    Parser parser = {.rx = rx, .nodes = nodes, .p = pattern};
    Flags flags = {.fold = fold, .multi = true, .ascii = bytes};
    Node *tree = alternatives(&parser, flags, 0);
    if (!parser.error && !*parser.p) {
        unsigned pc = emit(&parser, ACCEPT, 0, 0, NULL);
        if (word) {
            rx->boundaries = true;
            pc = emit(&parser, ASSERT, pc, RIGHT, NULL);
        }
        pc = lower(&parser, tree, pc);
        if (word) {
            pc = emit(&parser, ASSERT, pc, LEFT, NULL);
        }
        rx->entry = pc;
        if (!parser.error) {
            rx->minimum = minimum(tree);
            rx->required = required(tree);
            while (tree->kind == CAPTURE) {
                tree = tree->body;
            }
            if (!word) {
                if (tree->kind == ATOM) {
                    rx->run = tree->set;
                    rx->run_length = 1;
                }
                if (tree->kind == REPEAT && tree->body->kind == ATOM) {
                    rx->run = tree->body->set;
                    rx->run_length = tree->min;
                }
            }
            if (!rx->extended) {
                plan_probe(&parser, tree, word);
            }
            if (!parser.error) {
                rx_dispatch(rx);
                return rx;
            }
        }
    }
    rx_free(rx);
    return NULL;
}

void rx_free(Rx *rx) {
    if (!rx) {
        return;
    }
    g_ptr_array_unref(rx->sets);
    g_array_unref(rx->program);
    g_hash_table_unref(rx->names);
    g_free(rx);
}

int rx_group(const Rx *rx, const char *name) {
    unsigned n = GPOINTER_TO_UINT(g_hash_table_lookup(rx->names, name));
    return n ? (int)n : -1;
}

unsigned rx_groups(const Rx *rx) {
    return rx->slots / 2;
}
