#include "match.h"
#include <inttypes.h>
#include <sys/wait.h>
#include <sys/mman.h>

typedef struct {
    Matcher matcher;
    bool filenames, error;
    int64_t total, files, candidates;
    GHashTable *refresh;
    char *buffer;
} Search;

static char *read_stream(int fd, size_t *len) {
    GString *s = g_string_new(NULL);
    char buf[65536];
    for (;;) {
        ssize_t n = read(fd, buf, sizeof(buf));
        if (n < 0 && errno == EINTR) {
            continue;
        }
        if (n < 0) {
            fail("reading input: %s", strerror(errno));
        }
        if (!n) {
            break;
        }
        g_string_append_len(s, buf, n);
    }
    *len = s->len;
    return g_string_free(s, false);
}

static char *load(const char *path, size_t *len, GError **error) {
    if (!path) {
        return read_stream(STDIN_FILENO, len);
    }
    char *data = NULL;
    if (opt.pre) {
        char *args[] = {opt.pre, (char *)path, NULL};
        GPid child;
        int fd, status;
        if (!g_spawn_async_with_pipes(NULL, args, NULL,
                                      G_SPAWN_SEARCH_PATH | G_SPAWN_DO_NOT_REAP_CHILD, NULL, NULL,
                                      &child, NULL, &fd, NULL, error)) {
            return NULL;
        }
        data = read_stream(fd, len);
        close(fd);
        pid_t result;
        do {
            result = waitpid(child, &status, 0);
        } while (result < 0 && errno == EINTR);
        g_spawn_close_pid(child);
        if (result < 0 || status) {
            g_free(data);
            return NULL;
        }
    } else if (!g_file_get_contents(path, &data, len, error)) {
        return NULL;
    }
    return data;
}

static char *decode(char *data, size_t *len) {
    const char *encoding = opt.encoding;
    unsigned skip = 0;
    if (!encoding || !g_ascii_strcasecmp(encoding, "auto")) {
        encoding = NULL;
        if (*len >= 2 && !memcmp(data, "\xff\xfe", 2)) {
            encoding = "UTF-16LE";
            skip = 2;
        } else if (*len >= 2 && !memcmp(data, "\xfe\xff", 2)) {
            encoding = "UTF-16BE";
            skip = 2;
        } else if (*len >= 3 && !memcmp(data, "\xef\xbb\xbf", 3)) {
            skip = 3;
        }
    }
    if (!encoding || !g_ascii_strcasecmp(encoding, "utf-8") ||
        !g_ascii_strcasecmp(encoding, "utf8")) {
        if (skip) {
            *len -= skip;
            memmove(data, data + skip, *len);
            data[*len] = 0;
        }
        return data;
    }
    g_autoptr(GError) error = NULL;
    char *out = g_convert(data + skip, *len - skip, "UTF-8", encoding, NULL, len, &error);
    if (!out) {
        fail("%s", error->message);
    }
    g_free(data);
    return out;
}

enum { BUFFER_SIZE = 256 * 1024 };

static bool has_bom(const char *p, size_t len) {
    return (len >= 2 && (!memcmp(p, "\xff\xfe", 2) || !memcmp(p, "\xfe\xff", 2))) ||
           (len >= 3 && !memcmp(p, "\xef\xbb\xbf", 3));
}

static void print_buffer(Search *s, const char *name, const char *data, size_t len, bool explicit) {
    if (!opt.text && !(explicit && opt.count)) {
        const char *nul = memchr(data, 0, len);
        if (nul) {
            len = nul - data;
            if (len < 65536) {
                return;
            }
            while (len && data[len - 1] != '\n') {
                len--;
            }
        }
    }
    if (print_matches(&s->matcher, name, data, len, s->filenames)) {
        s->files++;
    }
}

static void process(Search *s, const char *path, bool explicit) {
    const char *name = path ? relative(cwd, path) : "<stdin>";
    s->candidates++;
    if (opt.files) {
        puts(name);
        s->files++;
        return;
    }
    struct stat st;
    size_t len = 0;
    g_autoptr(GMappedFile) mapping = NULL;
    if (s->buffer && !opt.pre && !opt.encoding) {
        int fd = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
        if (fd < 0) {
            return;
        }
        if (fstat(fd, &st) || !S_ISREG(st.st_mode)) {
            close(fd);
            return;
        }
        if (st.st_size >= BUFFER_SIZE) {
            mapping = g_mapped_file_new_from_fd(fd, false, NULL);
        } else if (st.st_size > 0) {
            // Keep one read buffer per worker. On a short read or a BOM,
            // fall through to the general loader and encoding conversion.
            ssize_t n = read(fd, s->buffer, st.st_size);
            if (n == st.st_size && !has_bom(s->buffer, n)) {
                close(fd);
                print_buffer(s, name, s->buffer, n, false);
                return;
            }
        }
        close(fd);
    } else if (path && (lstat(path, &st) || !S_ISREG(st.st_mode))) {
        if (explicit || opt.cmd == REPLACE) {
            fprintf(stderr, "gpp: cannot open %s\n", path);
            s->error = true;
        }
        return;
    }
    g_autoptr(GError) error = NULL;
    if (!s->buffer && path && !opt.pre && !opt.encoding && opt.cmd == SEARCH &&
        st.st_size >= BUFFER_SIZE) {
        mapping = g_mapped_file_new(path, false, NULL);
    }
    if (mapping) {
        len = g_mapped_file_get_length(mapping);
        const char *p = g_mapped_file_get_contents(mapping);
        if (!len || has_bom(p, len)) {
            g_clear_pointer(&mapping, g_mapped_file_unref);
        }
    }
    g_autofree char *owned = mapping ? NULL : load(path, &len, &error);
    char *data = mapping ? g_mapped_file_get_contents(mapping) : owned;
    if (!data) {
        if (explicit || opt.cmd == REPLACE || opt.pre) {
            fprintf(stderr, "gpp: %s: %s\n", name, error ? error->message : "preprocessor failed");
            s->error = true;
        }
        return;
    }
    if (opt.cmd == REPLACE) {
        int64_t before = s->total;
        if (!rewrite(&s->matcher, path, data, len, &st, &s->total)) {
            s->error = true;
        }
        if (before != s->total) {
            s->files++;
            if (!opt.dry) {
                int64_t id = covering(path, false);
                if (id) {
                    g_autofree char *root = root_path(id);
                    if (!root) {
                        return;
                    }
                    GHashTable *paths = g_hash_table_lookup(s->refresh, root);
                    if (!paths) {
                        paths = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, NULL);
                        g_hash_table_insert(s->refresh, g_steal_pointer(&root), paths);
                    }
                    g_hash_table_add(paths, g_strdup(path));
                }
            }
        }
        return;
    }
    if (!mapping) {
        owned = data = decode(owned, &len);
    }
    if (len >= (4 << 20) && !s->matcher.across && !s->filenames && (explicit || !path) &&
        opt.paths->len == 1 && !opt.quiet && !opt.files_only && !opt.only && !opt.json &&
        !opt.replacement && !opt.before && !opt.after && !opt.color && opt.limit == INT64_MAX) {
#ifdef MADV_SEQUENTIAL
        if (mapping) {
            madvise(data, len, MADV_SEQUENTIAL);
        }
#endif
        if (print_large(&s->matcher, data, len, !opt.text && !(explicit && opt.count))) {
            s->files++;
        }
        return;
    }
    print_buffer(s, name, data, len, explicit);
}

typedef struct {
    Search *result;
    GPtrArray *files;
    int next;
    GMutex lock;
} Batch;

static gpointer worker(gpointer data) {
    Batch *batch = data;
    Search local = {.matcher = worker_matcher(&batch->result->matcher),
                    .buffer = g_malloc(BUFFER_SIZE),
                    .filenames = batch->result->filenames};
    for (;;) {
        guint i = g_atomic_int_add(&batch->next, 1);
        if (i >= batch->files->len) {
            break;
        }
        process(&local, item(batch->files, i), false);
    }
    free_worker(&local.matcher);
    g_free(local.buffer);
    g_mutex_lock(&batch->lock);
    batch->result->files += local.files;
    batch->result->candidates += local.candidates;
    batch->result->error |= local.error;
    g_mutex_unlock(&batch->lock);
    return NULL;
}

static void parallel_search(Search *s, GPtrArray *files) {
    Batch batch = {.result = s, .files = files};
    GThread *threads[32];
    int count = workers();
    g_mutex_init(&batch.lock);
    for (int i = 1; i < count; i++) {
        threads[i] = g_thread_new("gpp", worker, &batch);
    }
    worker(&batch);
    for (int i = 1; i < count; i++) {
        g_thread_join(threads[i]);
    }
    g_mutex_clear(&batch.lock);
}

static int compare_files(gconstpointer a, gconstpointer b) {
    const char *pa = *(char *const *)a, *pb = *(char *const *)b;
    if (opt.sort && eq(opt.sort, "modified")) {
        struct stat x, y;
        if (!stat(pa, &x) && !stat(pb, &y) && x.st_mtime != y.st_mtime) {
            return x.st_mtime < y.st_mtime ? -1 : 1;
        }
    }
    return strcmp(pa, pb);
}

int search(void) {
    int64_t start = g_get_monotonic_time();
    if (!opt.files && !opt.patterns->len) {
        return 1;
    }
    if (opt.sort && !eq(opt.sort, "path") && !eq(opt.sort, "none") && !eq(opt.sort, "modified")) {
        fail("invalid sort: %s", opt.sort);
    }
    Search s = {0};
    if (!opt.files) {
        s.matcher = compile();
    }
    s.refresh =
        g_hash_table_new_full(g_str_hash, g_str_equal, g_free, (GDestroyNotify)g_hash_table_unref);
    struct stat in;
    bool pipe_input = !opt.paths->len && !opt.files && !opt.stdin_used && opt.cmd == SEARCH &&
                      !fstat(0, &in) &&
                      (S_ISFIFO(in.st_mode) || S_ISREG(in.st_mode) || S_ISSOCK(in.st_mode));
    if (!opt.paths->len) {
        g_ptr_array_add(opt.paths, pipe_input ? "-" : ".");
    }
    bool single = opt.paths->len == 1 && (eq(item(opt.paths, 0), "-") ||
                                          g_file_test(item(opt.paths, 0), G_FILE_TEST_IS_REGULAR));
    s.filenames = opt.filenames > 0 || (!opt.filenames && !single);
    g_autoptr(GHashTable) done = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, NULL);
    each (i, opt.paths) {
        const char *arg = item(opt.paths, i);
        if (eq(arg, "-") && opt.cmd == SEARCH && !opt.files) {
            process(&s, NULL, false);
            continue;
        }
        g_autofree char *path = canonical(arg);
        bool dir = g_file_test(path, G_FILE_TEST_IS_DIR);
        g_autoptr(GPtrArray) files = NULL;
        if (dir) {
            files = candidates(path, s.matcher.literals);
            if (opt.stats) {
                fprintf(stderr, "plan %.2f ms\n", (g_get_monotonic_time() - start) / 1000.);
            }
            if (!opt.dry) {
                start_daemon();
            }
            if (files->len >= 64 && opt.cmd == SEARCH && !opt.files && !opt.quiet &&
                (!opt.sort || eq(opt.sort, "none"))) {
                parallel_search(&s, files);
                continue;
            }
            if (opt.sort || opt.cmd == REPLACE) {
                g_ptr_array_sort(files, compare_files);
            }
        } else {
            files = g_ptr_array_new();
            if (!opt.files || allowed(base(path))) {
                g_ptr_array_add(files, path);
            }
        }
        each (j, files) {
            const char *file = item(files, j);
            if (opt.cmd == REPLACE && !g_hash_table_add(done, g_strdup(file))) {
                continue;
            }
            process(&s, file, !dir);
            if (opt.quiet && s.files) {
                break;
            }
        }
        if (opt.quiet && s.files) {
            break;
        }
    }
    if (opt.cmd == REPLACE) {
        GHashTableIter iter;
        gpointer key, paths;
        g_hash_table_iter_init(&iter, s.refresh);
        while (g_hash_table_iter_next(&iter, &key, &paths)) {
            update_paths(key, false, -1, paths);
        }
        fprintf(stderr,
                "gpp: %s %" PRId64 " match%s in %" PRId64 " file%s (%" PRId64 " candidates)\n",
                opt.dry ? "would replace" : "replaced", s.total, s.total == 1 ? "" : "es", s.files,
                s.files == 1 ? "" : "s", s.candidates);
    }
    if (opt.stats) {
        fprintf(stderr, "candidates %" PRId64 "\nfiles %" PRId64 "\ntotal %.2f ms\n", s.candidates,
                s.files, (g_get_monotonic_time() - start) / 1000.);
    }
    g_hash_table_unref(s.refresh);
    free_matcher(&s.matcher);
    return s.error ? 2 : s.files ? 0 : 1;
}
