#pragma once
#include <glib.h>
#include <sqlite3.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#include <stdint.h>
#include <stdbool.h>
#include <string.h>
#include <errno.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <fcntl.h>
#include <time.h>

typedef enum { SEARCH, REPLACE, INDEX, FIND, DU, LIST, FORGET, DAEMON, FSM } Command;

typedef struct {
    Command cmd;
    GPtrArray *patterns, *paths, *globs, *types, *exclude, *extensions;
    char *replacement, *encoding, *pre, *sort, *dir, *size, *changed;
    bool text, icase, smart, fixed, word, strict_regex, multi, invert, files_only, count, only,
        quiet, files;
    bool numbers, heading, json, fresh, stats, color, dry, hidden, no_ignore, full, all, stdin_used;
    bool everywhere, path, regex, reverse, details, absolute, bytes, apparent, install, uninstall,
        hook;
    int filenames;
    int64_t limit, before, after, depth, maxsize, memory;
} Options;

extern Options opt;
extern char *cwd, *cache, *exe;
extern sqlite3 *db;
#define item(a, i) ((char *)g_ptr_array_index((a), (i)))
#define each(i, a) for (guint i = 0; i < (a)->len; i++)
#define eq(a, b) (strcmp((a), (b)) == 0)
#define SQLINT(s, i) ((int64_t)sqlite3_column_int64(s, i))
#define SQLSTR(s, i) ((const char *)sqlite3_column_text(s, i))
#ifdef __APPLE__
#define CHANGE_TIME(st) ((st)->st_ctimespec)
#define MODIFIED_TIME(st) ((st)->st_mtimespec)
#else
#define CHANGE_TIME(st) ((st)->st_ctim)
#define MODIFIED_TIME(st) ((st)->st_mtim)
#endif
G_NORETURN void fail(const char *fmt, ...) G_GNUC_PRINTF(1, 2);
char *canonical(const char *path);
const char *relative(const char *root, const char *path);
const char *base(const char *path);
bool upper(const char *s);
bool allowed(const char *rel);
int search(void);
int names(void);
int monitor(void);
int daemon_run(void);
void start_daemon(void);
bool running(void);
void open_db(void);
void sql(const char *query);
sqlite3_stmt *prepare(const char *query);
void bindstr(sqlite3_stmt *s, int i, const char *v);
bool step(sqlite3_stmt *s);
int64_t covering(const char *path, bool names);
char *root_path(int64_t id);
int64_t refresh(const char *path, bool names, bool configure, int watcher);
int manage(void);

typedef struct {
    char **alternatives;
    char *required;
} Literals;

typedef void (*PublishFiles)(GPtrArray *files, void *data);
GPtrArray *candidates(const char *path, Literals literals, PublishFiles publish, void *data);
unsigned workers(void);
void parallel_for(unsigned count, void (*run)(unsigned, void *), void *data);
void watch_dir(int fd, const char *path);

typedef struct {
    bool names, hidden, no_ignore;
    int watcher;
    void (*visit)(void *, const char *, const struct stat *);
    void *data;
    bool (*unchanged)(void *, const char *, const struct stat *);
    void *snapshot;
} Walk;

void walk(Walk *w, const char *root);
void walk_index(Walk *w, const char *root);
void walk_change(Walk *w, const char *root, const char *file);
void filter_replacements(const char *root, GPtrArray *files);
void update_paths(const char *root, bool names, int fd, GHashTable *paths);
#ifdef __CYGWIN__
typedef struct {
    char *file;
    uint64_t journal;
    int64_t next;
} Journal;

GHashTable *journal_read(Journal *j, const char *root, int64_t id);
void journal_save(Journal *j);
#endif
