#include "gpp.h"
#include <inttypes.h>

static bool git(char **args, char **output) {
    int status;
    return g_spawn_sync(NULL, args, NULL, G_SPAWN_SEARCH_PATH | G_SPAWN_STDERR_TO_DEV_NULL, NULL,
                        NULL, output, NULL, &status, NULL) &&
           status == 0;
}

static int install_hook(void) {
    g_autofree char *top = NULL;
    if (!git((char *[]){"git", "rev-parse", "--show-toplevel", NULL}, &top)) {
        fail("not in a work tree");
    }
    g_strchomp(top);
    if (opt.uninstall) {
        git((char *[]){"git", "fsmonitor--daemon", "stop", NULL}, NULL);
        git((char *[]){"git", "config", "--unset", "core.fsmonitor", NULL}, NULL);
        return 0;
    }
    g_autofree char *quoted = g_shell_quote(exe);
    g_autofree char *command = g_strconcat(quoted, " fsmonitor", NULL);
    bool builtin = !opt.hook && git((char *[]){"git", "fsmonitor--daemon", "start", NULL}, NULL);
    if (!builtin && !covering(top, true)) {
        refresh(top, true, false, -1);
    }
    if (!git((char *[]){"git", "config", "core.fsmonitor", builtin ? "true" : command, NULL},
             NULL) ||
        !git((char *[]){"git", "config", "core.untrackedCache", "true", NULL}, NULL)) {
        fail("could not configure git");
    }
    fprintf(stderr, "enabled fsmonitor in %s\n", top);
    return 0;
}

static int64_t sequence(void) {
    sqlite3_stmt *s = prepare("SELECT max(seq) FROM changes");
    step(s);
    int64_t seq = SQLINT(s, 0);
    sqlite3_finalize(s);
    return seq;
}

static bool sync_daemon(int64_t seq) {
    g_autofree char *cookie = g_build_filename(cwd, ".git", "gpp-fsmonitor-XXXXXX", NULL);
    int fd = g_mkstemp(cookie);
    if (fd < 0) {
        return false;
    }
    close(fd);
    bool seen = false;
    sqlite3_stmt *s = prepare("SELECT 1 FROM changes WHERE seq>? AND path=?");
    sqlite3_bind_int64(s, 1, seq);
    bindstr(s, 2, cookie);
    for (int i = 0; i < 150; i++) {
        if (step(s)) {
            seen = true;
            break;
        }
        g_usleep(10000);
    }
    sqlite3_finalize(s);
    unlink(cookie);
    return seen;
}

int monitor(void) {
    if (opt.install || opt.uninstall) {
        return install_hook();
    }
    if (opt.paths->len && !eq(item(opt.paths, 0), "2")) {
        return 1;
    }
    int64_t id = covering(cwd, true), old = 0, from = 0;
    bool valid = opt.paths->len > 1 &&
                 sscanf(item(opt.paths, 1), "gpp:%" SCNd64 ":%" SCNd64, &old, &from) == 2;
    bool live = id && running() && sync_daemon(sequence());
    sql("BEGIN");
    int64_t end = sequence();
    printf("gpp:%" PRId64 ":%" PRId64 "%c", id, end, 0);
    if (!live || !valid || id != old || from < 0 || from > end || end - from > 100000) {
        fwrite("/\0", 1, 2, stdout);
    } else {
        sqlite3_stmt *s = prepare("SELECT DISTINCT path FROM changes WHERE root=? AND seq>?");
        sqlite3_bind_int64(s, 1, id);
        sqlite3_bind_int64(s, 2, from);
        while (step(s)) {
            const char *path = SQLSTR(s, 0), *rel = relative(cwd, path);
            if (eq(path, "/")) {
                fwrite("/\0", 1, 2, stdout);
                break;
            }
            if (rel != path && *rel && !eq(rel, ".git") && !g_str_has_prefix(rel, ".git/")) {
                fwrite(rel, 1, strlen(rel) + 1, stdout);
            }
        }
        sqlite3_finalize(s);
    }
    sql("COMMIT");
    return 0;
}
