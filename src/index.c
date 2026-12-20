#include "segment.h"
#include <inttypes.h>
sqlite3 *db;

void sql(const char *query) {
    if (sqlite3_exec(db, query, NULL, NULL, NULL) != SQLITE_OK) {
        fail("index: %s", sqlite3_errmsg(db));
    }
}

sqlite3_stmt *prepare(const char *query) {
    sqlite3_stmt *s;
    if (sqlite3_prepare_v2(db, query, -1, &s, NULL) != SQLITE_OK) {
        fail("index: %s", sqlite3_errmsg(db));
    }
    return s;
}

void bindstr(sqlite3_stmt *s, int i, const char *v) {
    if (sqlite3_bind_text(s, i, v, -1, SQLITE_TRANSIENT) != SQLITE_OK) {
        fail("index: %s", sqlite3_errmsg(db));
    }
}

bool step(sqlite3_stmt *s) {
    int rc = sqlite3_step(s);
    if (rc == SQLITE_ROW) {
        return true;
    }
    if (rc != SQLITE_DONE) {
        fail("index: %s", sqlite3_errmsg(db));
    }
    sqlite3_reset(s);
    return false;
}

void open_db(void) {
    if (db) {
        return;
    }
    if (g_mkdir_with_parents(cache, 0700)) {
        fail("%s: %s", cache, strerror(errno));
    }
    g_autofree char *path = g_build_filename(cache, "index-v3.sqlite3", NULL);
    if (sqlite3_open(path, &db) != SQLITE_OK) {
        fail("%s: %s", path, sqlite3_errmsg(db));
    }
    sqlite3_busy_timeout(db, 60000);
    sql("PRAGMA foreign_keys=ON;");
    sqlite3_stmt *version = prepare("PRAGMA user_version");
    bool ready = step(version) && SQLINT(version, 0) == 3;
    sqlite3_finalize(version);
    if (!ready) {
        sql("PRAGMA journal_mode=WAL");
    }
    if (ready && opt.cmd == SEARCH && !opt.fresh) {
        return;
    }
    sql("PRAGMA synchronous=NORMAL;");
    g_autofree char *budget =
        g_strdup_printf("PRAGMA cache_size=-%d", (int)CLAMP(opt.memory, 1, 65536) * 1024);
    sql(budget);
    if (!ready) {
        sql("CREATE TABLE IF NOT EXISTS roots(id INTEGER PRIMARY KEY AUTOINCREMENT,path TEXT,names "
            "INT,hidden INT,no_ignore INT,maxsize INT,updated INT, UNIQUE(path,names));"
            "CREATE TABLE IF NOT EXISTS segments(id INTEGER PRIMARY KEY AUTOINCREMENT,root INT "
            "REFERENCES roots ON DELETE CASCADE);"
            "CREATE INDEX IF NOT EXISTS by_root ON segments(root);"
            "CREATE TABLE IF NOT EXISTS changes(seq INTEGER PRIMARY KEY AUTOINCREMENT,root INT "
            "REFERENCES roots ON DELETE CASCADE,path TEXT);PRAGMA user_version=3;");
    }
}

static void prepare_writes(void) {
    sql("CREATE TEMP TABLE IF NOT EXISTS trash(id INTEGER PRIMARY KEY);"
        "CREATE TEMP TRIGGER IF NOT EXISTS retire AFTER DELETE ON segments BEGIN INSERT INTO trash "
        "VALUES(old.id); END;");
}

int64_t covering(const char *path, bool names) {
    open_db();
    sqlite3_stmt *s = prepare("SELECT id,path FROM roots WHERE names=? ORDER BY length(path) DESC");
    sqlite3_bind_int(s, 1, names);
    int64_t id = 0;
    while (step(s)) {
        if (relative(SQLSTR(s, 1), path) != path) {
            id = SQLINT(s, 0);
            break;
        }
    }
    sqlite3_finalize(s);
    return id;
}

char *root_path(int64_t id) {
    sqlite3_stmt *s = prepare("SELECT path FROM roots WHERE id=?");
    sqlite3_bind_int64(s, 1, id);
    char *path = step(s) ? g_strdup(SQLSTR(s, 0)) : NULL;
    sqlite3_finalize(s);
    return path;
}

static sqlite3_stmt *for_root(const char *query, int64_t id) {
    sqlite3_stmt *s = prepare(query);
    sqlite3_bind_int64(s, 1, id);
    return s;
}

static int by_path(const void *a, const void *b) {
    return strcmp(((const Entry *)a)->path, ((const Entry *)b)->path);
}

static Doc metadata(const struct stat *st) {
    struct timespec mt = MODIFIED_TIME(st), ct = CHANGE_TIME(st);
    return (Doc){
        .kind = S_ISDIR(st->st_mode)   ? 'd'
                : S_ISLNK(st->st_mode) ? 'l'
                                       : 'f',
        .size = st->st_size,
        .alloc = st->st_blocks * 512LL,
        .dev = st->st_nlink > 1 ? st->st_dev : 0,
        .ino = st->st_nlink > 1 ? st->st_ino : 0,
        .mtime = mt.tv_sec * 1000000000LL + mt.tv_nsec,
        .ctime = ct.tv_sec * 1000000000LL + ct.tv_nsec,
    };
}

static void record(void *data, const char *path, const struct stat *st) {
    Entry e = {.path = g_strdup(path), .doc = metadata(st)};
    g_array_append_val((GArray *)data, e);
}

static void release_path(void *p) {
    g_free(((Entry *)p)->path);
}

// Limit a watcher update to disjoint subtrees. In particular a file
// deletion also removes any descendants of a directory it replaced.
static GPtrArray *scopes(const char *root, GHashTable *paths) {
    if (!paths) {
        return NULL;
    }
    GPtrArray *out = g_ptr_array_new();
    GHashTableIter it;
    gpointer key;
    g_hash_table_iter_init(&it, paths);
    while (g_hash_table_iter_next(&it, &key, NULL)) {
        const char *path = key;
        if (relative(root, path) == path || eq(root, path)) {
            continue;
        }
        g_autofree char *parent = g_path_get_dirname(path);
        bool covered = false;
        while (!eq(parent, root) && !eq(parent, "/")) {
            if (g_hash_table_contains(paths, parent)) {
                covered = true;
                break;
            }
            char *slash = strrchr(parent, '/');
            if (!slash || slash == parent) {
                break;
            }
            *slash = 0;
        }
        if (!covered) {
            g_ptr_array_add(out, key);
        }
    }
    return out;
}

static void remember(Segment *s, unsigned j, GArray *out, GHashTable *shadow, bool last) {
    const char *path = doc_path(s, j);
    if (shadow) {
        if (g_hash_table_contains(shadow, path)) {
            return;
        }
        if (!last) {
            g_hash_table_add(shadow, (void *)path);
        }
    }
    if (s->docs[j].kind) {
        Entry e = {s->docs[j], (char *)path};
        g_array_append_val(out, e);
    }
}

static GArray *existing(GPtrArray *list, GPtrArray *changed) {
    g_autoptr(GHashTable) shadow = list->len > 1 ? g_hash_table_new(g_str_hash, g_str_equal) : NULL;
    GArray *out = g_array_new(false, false, sizeof(Entry));
    each (i, list) {
        Segment *s = g_ptr_array_index(list, i);
        bool last = i + 1 == list->len;
        if (!changed) {
            for (unsigned j = 0; j < s->count; j++) {
                remember(s, j, out, shadow, last);
            }
            continue;
        }
        each (k, changed) {
            const char *path = item(changed, k);
            unsigned j = lower_bound(s, path);
            if (j < s->count && eq(doc_path(s, j), path)) {
                remember(s, j, out, shadow, last);
            }
            g_autofree char *prefix = g_strconcat(path, "/", NULL);
            for (j = lower_bound(s, prefix);
                 j < s->count && g_str_has_prefix(doc_path(s, j), prefix); j++) {
                remember(s, j, out, shadow, last);
            }
        }
    }
    if (changed || list->len > 1) {
        g_array_sort(out, by_path);
    }
    return out;
}

// Keep the original base mapped and combine only the edits made since
// then. Newest records win, including deletions that still mask the base.
static void merge_edits(int64_t id, GPtrArray *list, GArray *delta) {
    g_autoptr(GHashTable) seen = g_hash_table_new(g_str_hash, g_str_equal);
    for (unsigned i = 0; i < delta->len; i++) {
        g_hash_table_add(seen, g_array_index(delta, Entry, i).path);
    }
    for (unsigned i = 0; i + 1 < list->len; i++) {
        Segment *s = g_ptr_array_index(list, i);
        for (unsigned j = 0; j < s->count; j++) {
            char *path = (char *)doc_path(s, j);
            if (g_hash_table_add(seen, path)) {
                Entry entry = {s->docs[j], path};
                g_array_append_val(delta, entry);
            }
        }
    }
    g_array_sort(delta, by_path);
    sqlite3_stmt *q = for_root("DELETE FROM segments WHERE root=?1 AND id > "
                               "(SELECT min(id) FROM segments WHERE root=?1)",
                               id);
    step(q);
    sqlite3_finalize(q);
}

static bool same(Doc a, Doc b) {
    return a.ctime == b.ctime && a.mtime == b.mtime && a.size == b.size && a.kind == b.kind &&
           a.alloc == b.alloc && a.ino == b.ino && a.dev == b.dev;
}

// Each path belongs to one directory job. Mark matching entries as the
// workers walk, leaving only edits and deletions for the sorted merge.
typedef struct {
    Segment *base;
    bool *matched;
} Snapshot;

static bool unchanged_file(void *data, const char *path, const struct stat *st) {
    Snapshot *snapshot = data;
    Segment *s = snapshot->base;
    unsigned j = lower_bound(s, path);
    if (j == s->count || !eq(path, doc_path(s, j)) || !same(metadata(st), s->docs[j])) {
        return false;
    }
    snapshot->matched[j] = true;
    return true;
}

// A full names snapshot contains every entry. If every path still exists
// with identical metadata, counting directory entries also detects additions.
// A discrepancy falls back to the ordinary walk and change log.
typedef struct {
    Segment *base;
    int count;
    int changed;
} Validation;

static int child_count(const char *path) {
    g_autoptr(GDir) dir = g_dir_open(path, 0, NULL);
    if (!dir) {
        return -1;
    }
    int n = 0;
    while (g_dir_read_name(dir)) {
        n++;
    }
    return n;
}

static void validate_block(unsigned block, void *data) {
    Validation *v = data;
    if (g_atomic_int_get(&v->changed)) {
        return;
    }
    int count = 0;
    unsigned start = block * 128;
    for (unsigned j = start; j < MIN(start + 128, v->base->count); j++) {
        const char *path = doc_path(v->base, j);
        struct stat st;
        if (lstat(path, &st) || !same(metadata(&st), v->base->docs[j])) {
            g_atomic_int_set(&v->changed, 1);
            return;
        }
        if (S_ISDIR(st.st_mode)) {
            int n = child_count(path);
            if (n < 0) {
                g_atomic_int_set(&v->changed, 1);
                return;
            }
            count += n;
        }
    }
    g_atomic_int_add(&v->count, count);
}

static bool unchanged_names(const char *root, Segment *base) {
    Validation v = {.base = base, .count = child_count(root)};
    if (v.count < 0 || base->count > INT_MAX || relative(root, cache) != cache) {
        return false;
    }
    parallel_for((base->count + 127) / 128, validate_block, &v);
    return !v.changed && (unsigned)v.count == base->count;
}

static bool rules_changed(GHashTable *paths) {
    GHashTableIter it;
    gpointer key;
    g_hash_table_iter_init(&it, paths);
    while (g_hash_table_iter_next(&it, &key, NULL)) {
        if (eq(base(key), ".gitignore") || eq(base(key), ".ignore") ||
            g_str_has_suffix(key, "/.git/info/exclude")) {
            return true;
        }
    }
    return false;
}

static int64_t reconcile(const char *path, bool names, bool configure, int watcher,
                         GHashTable *changes, bool create) {
    open_db();
    if (!g_file_test(path, G_FILE_TEST_IS_DIR)) {
        if (opt.cmd == DAEMON) {
            return 0;
        }
        fail("%s: not a directory", path);
    }
    prepare_writes();
    sql("BEGIN IMMEDIATE;");
    int64_t id = covering(path, names);
    g_autofree char *root = id ? root_path(id) : g_strdup(path);
    if (!eq(root, path)) {
        configure = false;
    }
    bool first = !id;
    if (first && !create) {
        sql("ROLLBACK");
        return 0;
    }
    bool rebuild = opt.full;
    if (configure && id) {
        sqlite3_stmt *previous =
            for_root("SELECT hidden,no_ignore,maxsize FROM roots WHERE id=?", id);
        step(previous);
        rebuild |= SQLINT(previous, 0) != opt.hidden || SQLINT(previous, 1) != opt.no_ignore ||
                   SQLINT(previous, 2) != opt.maxsize;
        sqlite3_finalize(previous);
    }
    // An upsert advances SQLite's AUTOINCREMENT sequence even if all
    // settings are identical. Keep an unchanged content refresh read-only.
    if (first || (configure && rebuild)) {
        sqlite3_stmt *s =
            prepare("INSERT INTO roots(path,names,hidden,no_ignore,maxsize) VALUES(?,?,?,?,?) "
                    "ON CONFLICT(path,names) DO UPDATE SET "
                    "hidden=excluded.hidden,no_ignore=excluded.no_ignore,maxsize=excluded.maxsize");
        bindstr(s, 1, root);
        sqlite3_bind_int(s, 2, names);
        sqlite3_bind_int(s, 3, opt.hidden);
        sqlite3_bind_int(s, 4, opt.no_ignore);
        sqlite3_bind_int64(s, 5, opt.maxsize);
        step(s);
        sqlite3_finalize(s);
        id = covering(root, names);
        s = prepare("DELETE FROM roots WHERE names=? AND substr(path,1,length(?))=? AND path<>?");
        g_autofree char *prefix = g_build_filename(root, "/", NULL);
        sqlite3_bind_int(s, 1, names);
        bindstr(s, 2, prefix);
        bindstr(s, 3, prefix);
        bindstr(s, 4, root);
        step(s);
        sqlite3_finalize(s);
    }
    sqlite3_stmt *config = for_root("SELECT hidden,no_ignore,maxsize FROM roots WHERE id=?", id);
    step(config);

    g_autoptr(GArray) current = g_array_new(false, false, sizeof(Entry));
    g_array_set_clear_func(current, release_path);
    Walk w = {.names = names,
              .hidden = SQLINT(config, 0),
              .no_ignore = SQLINT(config, 1),
              .watcher = watcher,
              .visit = record,
              .data = current};
    int64_t limit = SQLINT(config, 2);
    sqlite3_finalize(config);
    g_autoptr(GPtrArray) list = rebuild ? g_ptr_array_new() : segments(id);
    if (names && !changes && watcher < 0 && list->len == 1 &&
        unchanged_names(root, g_ptr_array_index(list, 0))) {
        sqlite3_stmt *stamp =
            for_root("UPDATE roots SET updated=strftime('%s','now') WHERE id=?", id);
        step(stamp);
        sqlite3_finalize(stamp);
        sql("COMMIT");
        return id;
    }
    const char *via = changes ? "watcher" : "full scan";
#ifdef __CYGWIN__
    Journal journal = {0};
    g_autoptr(GHashTable) events = NULL;
    if (!names && !changes) {
        events = journal_read(&journal, root, id);
        if (events && !first && !rebuild) {
            changes = events;
            via = "usn journal";
        }
    }
#endif
    if (changes && !names && rules_changed(changes)) {
        changes = NULL;
    }

    if (rebuild || !list->len) {
        changes = NULL;
    }
    g_autoptr(GPtrArray) paths = scopes(root, changes);
    Snapshot snapshot = {0};
    g_autofree bool *matched = NULL;
    if (!paths && !names && list->len == 1) {
        snapshot.base = g_ptr_array_index(list, 0);
        snapshot.matched = matched = g_new0(bool, snapshot.base->count);
        w.unchanged = unchanged_file;
        w.snapshot = &snapshot;
    }
    if (paths) {
        each (i, paths) {
            walk_change(&w, root, item(paths, i));
        }
    } else {
        walk_index(&w, root);
    }
    g_array_sort(current, by_path);
    g_autoptr(GArray) old = NULL;
    if (matched) {
        old = g_array_new(false, false, sizeof(Entry));
        for (unsigned i = 0; i < snapshot.base->count; i++) {
            if (!matched[i]) {
                remember(snapshot.base, i, old, NULL, true);
            }
        }
    } else {
        old = existing(list, paths);
    }
    g_autoptr(GArray) delta = g_array_new(false, false, sizeof(Entry));
    unsigned added = 0, changed = 0, removed = 0;
    bool compact = first || rebuild || !list->len;
    if (compact) {
        added = current->len;
    } else {
        unsigned i = 0, j = 0;
        while (i < old->len || j < current->len) {
            Entry *a = i < old->len ? &g_array_index(old, Entry, i) : NULL;
            Entry *b = j < current->len ? &g_array_index(current, Entry, j) : NULL;
            int diff = !a ? 1 : !b ? -1 : by_path(a, b);
            if (diff <= 0) {
                i++;
            }
            if (diff >= 0) {
                j++;
            }
            if (diff < 0) {
                Entry deletion = {.path = a->path};
                g_array_append_val(delta, deletion);
                removed++;
            } else {
                if (!diff && same(a->doc, b->doc)) {
                    continue;
                }
                if (diff) {
                    added++;
                } else {
                    changed++;
                }
                g_array_append_val(delta, *b);
            }
        }
    }
    if (names) {
        sqlite3_stmt *log = for_root("INSERT INTO changes(root,path) VALUES(?,?)", id);
        if (compact) {
            bindstr(log, 2, "/");
            step(log);
        } else {
            for (unsigned i = 0; i < delta->len; i++) {
                bindstr(log, 2, g_array_index(delta, Entry, i).path);
                step(log);
            }
        }
        sqlite3_finalize(log);
        sql("DELETE FROM changes WHERE seq < (SELECT max(seq)-100000 FROM changes)");
    }
    if (compact) {
        discard_segments(id);
    } else if (list->len >= 32 && delta->len) {
        merge_edits(id, list, delta);
    }
    write_segment(id, compact ? current : delta, names, limit);
    if (names) {
        sqlite3_stmt *update =
            for_root("UPDATE roots SET updated=strftime('%s','now') WHERE id=?", id);
        step(update);
        sqlite3_finalize(update);
    }
    sql("COMMIT");
    clean_segments();
#ifdef __CYGWIN__
    journal_save(&journal);
#endif
    if (opt.cmd == INDEX || opt.stats) {
        fprintf(stderr, "%s %s: +%u ~%u -%u via %s\n", first ? "indexed" : "refreshed", root, added,
                changed, removed, via);
    }
    return id;
}

int64_t refresh(const char *path, bool names, bool configure, int watcher) {
    return reconcile(path, names, configure, watcher, NULL, true);
}

void update_paths(const char *root, bool names, int fd, GHashTable *paths) {
    reconcile(root, names, false, fd, paths, false);
}

typedef struct {
    const char *root;
    GPtrArray *files;
} Plain;

static void collect(void *data, const char *path, const struct stat *st) {
    (void)st;
    Plain *p = data;
    if (allowed(relative(p->root, path))) {
        g_ptr_array_add(p->files, g_strdup(path));
    }
}

GPtrArray *candidates(const char *path, Literals literals, PublishFiles publish, void *data) {
    GPtrArray *files = g_ptr_array_new_with_free_func(g_free);
    int64_t id = covering(path, false);
    if (!id) {
        Plain plain = {path, files};
        Walk w = {.watcher = -1, .visit = collect, .data = &plain};
        if (!eq(path, "/") && !eq(path, g_get_home_dir()) && exe && !opt.dry) {
            char *args[] = {exe, "index", "--", (char *)path, NULL};
            g_spawn_async(NULL, args, NULL, G_SPAWN_STDOUT_TO_DEV_NULL | G_SPAWN_STDERR_TO_DEV_NULL,
                          NULL, NULL, NULL, NULL);
        }
        walk(&w, path);
        return files;
    }
    if (opt.fresh) {
        id = refresh(path, false, false, -1);
    }

    g_autoptr(GPtrArray) list = segments(id);
    select_files(list, path, literals, files, publish, data);
    if (opt.cmd == REPLACE && files->len) {
        sqlite3_stmt *config = for_root("SELECT no_ignore FROM roots WHERE id=?", id);
        bool use_rules = !step(config) || !SQLINT(config, 0);
        sqlite3_finalize(config);
        if (use_rules) {
            filter_replacements(path, files);
        }
    }
    return files;
}

int manage(void) {
    open_db();
    if (opt.cmd == LIST) {
        sqlite3_stmt *s = prepare("SELECT path,names,id FROM roots ORDER BY path");
        bool live = running();
        while (step(s)) {
            g_autoptr(GPtrArray) list = segments(SQLINT(s, 2));
            g_autoptr(GArray) live_docs = existing(list, NULL);
            printf("%s\t%" PRId64 " %s\tdaemon %s\n", SQLSTR(s, 0), (int64_t)live_docs->len,
                   SQLINT(s, 1) ? "names" : "files", live ? "yes" : "no");
        }
        sqlite3_finalize(s);
        return 0;
    }
    if (opt.cmd == FORGET) {
        prepare_writes();
    }
    if (opt.cmd == FORGET && opt.all) {
        sql("DELETE FROM roots; VACUUM;");
        clean_segments();
        return 0;
    }
    g_autofree char *path = canonical(opt.dir);
    if (opt.cmd == INDEX) {
        refresh(path, false, true, -1);
        start_daemon();
        return 0;
    }
    int64_t id = covering(path, false);
    if (!id) {
        id = covering(path, true);
    }
    if (!id) {
        fprintf(stderr, "no index covers %s\n", path);
        return 1;
    }
    sqlite3_stmt *s = for_root("DELETE FROM roots WHERE id=?", id);
    step(s);
    sqlite3_finalize(s);
    clean_segments();
    return 0;
}
