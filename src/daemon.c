#include "gpp.h"
#include <sys/file.h>
#include <poll.h>
#ifdef __linux__
#include <sys/inotify.h>
#endif

static int daemon_lock(void) {
    g_autofree char *path = g_build_filename(cache, "daemon.lock", NULL);
    int fd = open(path, O_CREAT | O_RDWR | O_CLOEXEC, 0600);
    if (fd < 0) {
        fail("%s: %s", path, strerror(errno));
    }
    if (flock(fd, LOCK_EX | LOCK_NB)) {
        close(fd);
        return -1;
    }
    return fd;
}

bool running(void) {
    int fd = daemon_lock();
    if (fd < 0) {
        return true;
    }
    close(fd);
    return false;
}

void start_daemon(void) {
    if (getenv("GPP_NO_DAEMON") || !exe || running()) {
        return;
    }
    char *args[] = {exe, "daemon", NULL};
    g_spawn_async(NULL, args, NULL, G_SPAWN_STDOUT_TO_DEV_NULL | G_SPAWN_STDERR_TO_DEV_NULL, NULL,
                  NULL, NULL, NULL);
}

#ifdef __linux__
static bool missing;
static GHashTable *watches;

static bool drain(int fd, GHashTable *changes) {
    _Alignas(struct inotify_event) char buffer[65536];
    ssize_t n;
    bool overflow = false;
    while ((n = read(fd, buffer, sizeof(buffer))) > 0) {
        for (ssize_t pos = 0; pos < n;) {
            struct inotify_event *ev = (void *)(buffer + pos);
            pos += sizeof(*ev) + ev->len;
            if (ev->mask & IN_Q_OVERFLOW) {
                overflow = true;
                continue;
            }
            gpointer key = GINT_TO_POINTER(ev->wd);
            if (ev->mask & IN_IGNORED) {
                g_hash_table_remove(watches, key);
                continue;
            }
            const char *dir = g_hash_table_lookup(watches, key);
            if (!dir || !ev->len) {
                continue;
            }
            g_hash_table_add(changes, g_build_filename(dir, ev->name, NULL));
        }
    }
    return overflow;
}
#endif
void watch_dir(int fd, const char *path) {
#ifdef __linux__
    if (fd < 0) {
        return;
    }
    int wd = inotify_add_watch(
        fd, path, IN_CREATE | IN_DELETE | IN_CLOSE_WRITE | IN_MOVE | IN_ATTRIB | IN_MODIFY);
    if (wd < 0 && !missing) {
        missing = true;
        fprintf(stderr, "gpp: cannot watch %s: %s, rescanning every 30 seconds\n", path,
                strerror(errno));
    } else {
        g_hash_table_replace(watches, GINT_TO_POINTER(wd), g_strdup(path));
    }
#else
    (void)fd;
    (void)path;
#endif
}

static int64_t latest(void) {
    sqlite3_stmt *s = prepare("SELECT max(id) FROM roots");
    step(s);
    int64_t id = SQLINT(s, 0);
    sqlite3_finalize(s);
    return id;
}

int daemon_run(void) {
    open_db();
    int lock = daemon_lock();
    each (i, opt.paths) {
        g_autofree char *path = canonical(item(opt.paths, i));
        refresh(path, false, false, -1);
    }
    if (lock < 0) {
        fprintf(stderr, "gpp: daemon already running\n");
        return 0;
    }
    int fd = -1;
#ifdef __linux__
    fd = inotify_init1(IN_NONBLOCK | IN_CLOEXEC);
    watches = g_hash_table_new_full(g_direct_hash, g_direct_equal, NULL, g_free);
#endif
    g_autoptr(GHashTable) changes = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, NULL);
    bool overflow = false;
    int64_t id = 0, next = 0;
    for (;;) {
        int64_t now = g_get_monotonic_time();
        bool full = overflow || now >= next || id != latest();
        if (full || g_hash_table_size(changes)) {
            id = latest();
            sqlite3_stmt *s = prepare("SELECT path,names FROM roots");
            g_autoptr(GPtrArray) paths = g_ptr_array_new_with_free_func(g_free);
            while (step(s)) {
                g_ptr_array_add(paths,
                                g_strdup_printf("%d%s", sqlite3_column_int(s, 1), SQLSTR(s, 0)));
            }
            sqlite3_finalize(s);
            each (i, paths) {
                const char *path = item(paths, i) + 1;
                bool names = item(paths, i)[0] == '1';
                if (!g_file_test(path, G_FILE_TEST_IS_DIR)) {
                    continue;
                }
                update_paths(path, names, fd, full ? NULL : changes);
                if (!next) {
                    fprintf(stderr, "%s live: %s\n", names ? "names" : "index", path);
                }
            }
            if (full) {
                next = g_get_monotonic_time() + (fd < 0 ? 250000 : 30000000);
            }
            overflow = false;
            g_hash_table_remove_all(changes);
        }
#ifdef __linux__
        struct pollfd p = {fd, POLLIN, 0};
        if (poll(&p, 1, 200) > 0) {
            g_usleep(15000);
            overflow = drain(fd, changes);
        }
#else
        g_usleep(150000);
#endif
    }
}
