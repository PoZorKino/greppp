#include "gpp.h"
#include <fnmatch.h>

static const struct {
    const char *name, *patterns;
} types[] = {

#include "types.inc"
};

static bool match_type(GPtrArray *list, const char *name) {
    each (i, list) {
        const char *key = item(list, i);
        bool known = eq(key, "all");
        for (size_t j = 0; j < G_N_ELEMENTS(types); j++) {
            if (!eq(key, "all") && !eq(types[j].name, key)) {
                continue;
            }
            known = true;
            g_auto(GStrv) globs = g_strsplit(types[j].patterns, ",", -1);
            for (char **p = globs; *p; p++) {
                if (!fnmatch(*p, name, 0)) {
                    return true;
                }
            }
        }
        if (!known) {
            fail("unknown file type: %s", key);
        }
    }
    return false;
}

// Only a whole ** component can cross directory boundaries. Try zero
// directories first, then retry the suffix one component farther along.
static bool globstar(const char *pattern, const char *path) {
    g_auto(GStrv) parts = g_strsplit(pattern, "/", -1);
    g_auto(GStrv) names = g_strsplit(path, "/", -1);
    char **part = parts, **name = names, **suffix = NULL, **retry = NULL;
    while (*name) {
        if (*part && eq(*part, "**")) {
            if (!part[1]) {
                return true;
            }
            suffix = ++part;
            retry = name;
        } else if (*part && !fnmatch(*part, *name, 0)) {
            part++;
            name++;
        } else if (suffix) {
            name = ++retry;
            part = suffix;
        } else {
            return false;
        }
    }
    // A trailing "/**" matches descendants, not the directory itself.
    return !*part;
}

static bool glob_match(const char *pattern, const char *rel) {
    // Expand alternatives before consuming a leading slash so each
    // expanded pattern retains its anchor to the rule's directory.
    const char *brace = strchr(pattern, '{');
    const char *end = brace ? strchr(brace, '}') : NULL;
    if (end) {
        g_autofree char *part = g_strndup(brace + 1, end - brace - 1);
        g_auto(GStrv) alts = g_strsplit(part, ",", -1);
        for (char **p = alts; *p; p++) {
            g_autofree char *alt =
                g_strdup_printf("%.*s%s%s", (int)(brace - pattern), pattern, *p, end + 1);
            if (glob_match(alt, rel)) {
                return true;
            }
        }
        return false;
    }
    const char *path = strchr(pattern, '/') ? rel : base(rel);
    if (*pattern == '/') {
        pattern++;
    }
    // Stripping the leading slash from /** leaves a recursive wildcard.
    if (eq(pattern, "**") || (strstr(pattern, "**") && strchr(pattern, '/'))) {
        return globstar(pattern, path);
    }
    return !fnmatch(pattern, path, FNM_PATHNAME);
}

bool allowed(const char *rel) {
    bool positive = false, hit = false, matched = false;
    each (i, opt.globs) {
        const char *g = item(opt.globs, i);
        bool include = *g != '!';
        positive |= include;
        if (glob_match(g + !include, rel)) {
            matched = true;
            hit = include;
        }
    }
    if (matched ? !hit : positive) {
        return false;
    }
    return opt.cmd == FIND || ((!opt.types->len || match_type(opt.types, base(rel))) &&
                               !match_type(opt.exclude, base(rel)));
}

typedef struct {
    char *pattern;
    size_t len;
    bool folder, negate, exact, suffix, relative;
    char initial;
} Rule;

typedef struct RuleSet {
    struct RuleSet *parent;
    char *dir;
    GArray *list;
    int refs;
} RuleSet;

static RuleSet *retain(RuleSet *set) {
    if (set) {
        g_atomic_int_inc(&set->refs);
    }
    return set;
}

static void release(gpointer data) {
    RuleSet *set = data;
    while (set && g_atomic_int_dec_and_test(&set->refs)) {
        RuleSet *parent = set->parent;
        for (unsigned i = 0; i < set->list->len; i++) {
            g_free(g_array_index(set->list, Rule, i).pattern);
        }
        g_array_unref(set->list);
        g_free(set->dir);
        g_free(set);
        set = parent;
    }
}

static void load_rules(RuleSet *rules, const char *name) {
    g_autofree char *file = g_build_filename(rules->dir, name, NULL);
    g_autofree char *data = NULL;
    if (!g_file_test(file, G_FILE_TEST_IS_REGULAR) ||
        !g_file_get_contents(file, &data, NULL, NULL)) {
        return;
    }
    g_auto(GStrv) lines = g_strsplit(data, "\n", -1);
    for (char **p = lines; *p; p++) {
        char *pattern = *p;
        size_t end = strlen(pattern);
        if (end && pattern[end - 1] == '\r') {
            pattern[--end] = 0;
        }
        // Only unescaped trailing spaces are padding. Leave the escape
        // intact so fnmatch can distinguish a literal space in a filename.
        while (end && pattern[end - 1] == ' ') {
            size_t start = end - 1;
            while (start && pattern[start - 1] == '\\') {
                start--;
            }
            if ((end - 1 - start) % 2) {
                break;
            }
            pattern[--end] = 0;
        }
        if (!*pattern || *pattern == '#') {
            continue;
        }
        Rule rule = {.negate = *pattern == '!'};
        pattern += rule.negate;
        rule.folder = g_str_has_suffix(pattern, "/");
        if (rule.folder) {
            pattern[strlen(pattern) - 1] = 0;
        }
        if (!*pattern) {
            continue;
        }
        const char *special = "*?[]\\{";
        rule.relative = strchr(pattern, '/') != NULL;
        rule.exact = !strpbrk(pattern, special);
        rule.suffix = !rule.relative && *pattern == '*' && !strpbrk(pattern + 1, special);
        if (rule.exact && *pattern == '/') {
            pattern++;
        }
        if (rule.suffix) {
            pattern++;
        }
        if (!rule.suffix && !strchr(special, *pattern) && *pattern != '/' &&
            !strchr(pattern, '{')) {
            rule.initial = *pattern;
        }
        rule.len = strlen(pattern);
        rule.pattern = g_strdup(pattern);
        g_array_append_val(rules->list, rule);
    }
}

static bool ignored(const RuleSet *rules, const char *path, const char *name, bool dir,
                    bool hidden) {
    size_t len = strlen(name);
    for (; rules; rules = rules->parent) {
        if (!rules->list->len) {
            continue;
        }
        const char *rel = relative(rules->dir, path);
        for (unsigned n = rules->list->len; n; n--) {
            const Rule *r = &g_array_index(rules->list, Rule, n - 1);
            if (r->folder && !dir) {
                continue;
            }
            const char *subject = r->relative ? rel : name;
            if (r->initial && *subject != r->initial) {
                continue;
            }
            bool match;
            if (r->exact) {
                match = r->relative ? eq(rel, r->pattern)
                                    : len == r->len && !memcmp(name, r->pattern, len);
            } else if (r->suffix) {
                match = len >= r->len && !memcmp(name + len - r->len, r->pattern, r->len);
            } else {
                match = glob_match(r->pattern, rel);
            }
            if (match) {
                return !r->negate;
            }
        }
    }
    return hidden;
}

static RuleSet *directory_rules(const char *dir, RuleSet *parent) {
    RuleSet *rules = g_new0(RuleSet, 1);
    rules->dir = g_strdup(dir);
    rules->refs = 1;
    rules->parent = retain(parent);
    rules->list = g_array_new(false, false, sizeof(Rule));
    if (!parent) {
        load_rules(rules, ".git/info/exclude");
    }
    load_rules(rules, ".gitignore");
    load_rules(rules, ".ignore");
    return rules;
}

// Paths are canonical. Load ancestors from the repository boundary down
// so anchored patterns stay relative to the directory that defined them.
// An excluded directory must be pruned even when the walk starts inside it.
static bool parent_rules(const char *dir, RuleSet **out) {
    g_autofree char *git = g_build_filename(dir, ".git", NULL);
    if (eq(dir, "/") || g_file_test(git, G_FILE_TEST_EXISTS)) {
        return true;
    }
    g_autofree char *parent = g_path_get_dirname(dir);
    RuleSet *above = NULL;
    if (!parent_rules(parent, &above)) {
        return false;
    }
    RuleSet *rules = directory_rules(parent, above);
    release(above);
    if (ignored(rules, dir, base(dir), true, false)) {
        release(rules);
        return false;
    }
    *out = rules;
    return true;
}

static bool start_walk(Walk *w, const char *root, RuleSet **parent) {
    return w->names || w->no_ignore || parent_rules(root, parent);
}

// An index may predate an ignore edit. Cache each directory's current
// rules for this replacement only. NULL marks a pruned subtree.
static RuleSet *replacement_rules(GHashTable *dirs, const char *dir) {
    gpointer cached;
    if (g_hash_table_lookup_extended(dirs, dir, NULL, &cached)) {
        return cached;
    }
    g_autofree char *parent = g_path_get_dirname(dir);
    if (eq(parent, dir)) {
        return NULL;
    }
    RuleSet *above = replacement_rules(dirs, parent);
    RuleSet *rules = NULL;
    if (above && !ignored(above, dir, base(dir), true, false)) {
        rules = directory_rules(dir, above);
    }
    g_hash_table_insert(dirs, g_strdup(dir), rules);
    return rules;
}

void filter_replacements(const char *root, GPtrArray *files) {
    RuleSet *parent = NULL;
    if (!parent_rules(root, &parent)) {
        g_ptr_array_set_size(files, 0);
        return;
    }
    g_autoptr(GHashTable) dirs = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, release);
    g_hash_table_insert(dirs, g_strdup(root), directory_rules(root, parent));
    release(parent);
    for (unsigned i = files->len; i; i--) {
        const char *file = item(files, i - 1);
        g_autofree char *dir = g_path_get_dirname(file);
        RuleSet *rules = replacement_rules(dirs, dir);
        if (!rules || ignored(rules, file, base(file), false, false)) {
            g_ptr_array_remove_index_fast(files, i - 1);
        }
    }
}

typedef struct {
    char *dir;
    RuleSet *parent;
} Directory;

typedef struct {
    Walk *walk;
    GAsyncQueue *queue;
    int pending;
    unsigned threads;
    GArray *results[32];
    GMutex watch_lock;
} Traversal;

static void submit(Traversal *t, const char *dir, RuleSet *parent) {
    Directory *job = g_new(Directory, 1);
    *job = (Directory){g_strdup(dir), retain(parent)};
    g_atomic_int_inc(&t->pending);
    g_async_queue_push(t->queue, job);
}

static void walk_dir(Walk *w, const char *dir, RuleSet *parent, const char *changed, Traversal *t) {
    if (w->watcher >= 0) {
        if (t) {
            g_mutex_lock(&t->watch_lock);
        }
        watch_dir(w->watcher, dir);
        if (t) {
            g_mutex_unlock(&t->watch_lock);
        }
    }
    g_autoptr(GDir) stream = changed ? NULL : g_dir_open(dir, 0, NULL);
    if (!changed && !stream) {
        return;
    }
    RuleSet *rules = NULL;
    if (!w->names && !w->no_ignore) {
        rules = directory_rules(dir, parent);
    }
    const char *slash = changed ? strchr(changed, '/') : NULL;
    g_autofree char *component = slash ? g_strndup(changed, slash - changed) : NULL;
    const char *name = changed ? (slash ? component : changed) : g_dir_read_name(stream);
    for (; name; name = changed ? NULL : g_dir_read_name(stream)) {
        g_autofree char *path = g_strconcat(dir, eq(dir, "/") ? "" : "/", name, NULL);
        if (eq(path, cache)) {
            continue;
        }
        struct stat st;
        if (lstat(path, &st)) {
            continue;
        }
        bool folder = S_ISDIR(st.st_mode);
        if (!w->names && ignored(rules, path, name, folder, !w->hidden && name[0] == '.')) {
            continue;
        }
        if (!slash && (w->names || S_ISREG(st.st_mode))) {
            if (!w->unchanged || !w->unchanged(w->snapshot, path, &st)) {
                w->visit(w->data, path, &st);
            }
        }
        if (folder) {
            if (t) {
                submit(t, path, rules);
            } else {
                walk_dir(w, path, rules, slash ? slash + 1 : NULL, NULL);
            }
        }
    }
    release(rules);
}

// Each worker appends to a private array. The last outstanding directory
// wakes the other workers only after all its children have been submitted.
static void consume(unsigned i, void *arg) {
    Traversal *t = arg;
    Walk w = *t->walk;
    t->results[i] = g_array_new(false, false, g_array_get_element_size(w.data));
    w.data = t->results[i];
    for (;;) {
        gpointer data = g_async_queue_pop(t->queue);
        if (data == t) {
            return;
        }
        Directory *job = data;
        walk_dir(&w, job->dir, job->parent, NULL, t);
        release(job->parent);
        g_free(job->dir);
        g_free(job);
        if (g_atomic_int_dec_and_test(&t->pending)) {
            for (unsigned j = 1; j < t->threads; j++) {
                g_async_queue_push(t->queue, t);
            }
            return;
        }
    }
}

void walk_index(Walk *w, const char *root) {
    RuleSet *parent = NULL;
    if (!start_walk(w, root, &parent)) {
        return;
    }
    Traversal t = {.walk = w, .queue = g_async_queue_new(), .threads = workers()};
    g_mutex_init(&t.watch_lock);
    submit(&t, root, parent);
    release(parent);
    parallel_for(t.threads, consume, &t);
    for (unsigned i = 0; i < t.threads; i++) {
        GArray *a = t.results[i];
        if (a->len) {
            g_array_append_vals(w->data, a->data, a->len);
        }
        g_array_unref(a);
    }
    g_mutex_clear(&t.watch_lock);
    g_async_queue_unref(t.queue);
}

void walk(Walk *w, const char *root) {
    RuleSet *parent = NULL;
    if (start_walk(w, root, &parent)) {
        walk_dir(w, root, parent, NULL, NULL);
        release(parent);
    }
}

void walk_change(Walk *w, const char *root, const char *file) {
    RuleSet *parent = NULL;
    if (start_walk(w, root, &parent)) {
        walk_dir(w, root, parent, relative(root, file), NULL);
        release(parent);
    }
}
