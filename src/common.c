#include "gpp.h"
#include <stdarg.h>
#include <pthread.h>

unsigned workers(void) {
    const char *env = getenv("GPP_THREADS");
    int count = env ? atoi(env) : (int)g_get_num_processors();
    return CLAMP(count, 1, 32);
}

typedef struct {
    unsigned count;
    int next;
    void (*run)(unsigned, void *);
    void *data;
} Jobs;

static gpointer run_jobs(gpointer arg) {
    Jobs *jobs = arg;
    for (;;) {
        unsigned i = g_atomic_int_add(&jobs->next, 1);
        if (i >= jobs->count) {
            break;
        }
        jobs->run(i, jobs->data);
    }
    return NULL;
}

void parallel_for(unsigned count, void (*run)(unsigned, void *), void *data) {
    Jobs jobs = {count, 0, run, data};
    pthread_t threads[32];
    unsigned n = MIN(count, workers());
    for (unsigned i = 1; i < n; i++) {
        if (pthread_create(&threads[i], NULL, run_jobs, &jobs)) {
            n = i;
            break;
        }
    }
    run_jobs(&jobs);
    for (unsigned i = 1; i < n; i++) {
        pthread_join(threads[i], NULL);
    }
}

Options opt;
char *cwd, *cache, *exe;

void fail(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    fputs("gpp: ", stderr);
    vfprintf(stderr, fmt, ap);
    va_end(ap);
    fputc('\n', stderr);
    exit(2);
}

char *canonical(const char *path) {
    char *p = realpath(path, NULL);
    if (!p) {
        fail("%s: %s", path, strerror(errno));
    }
    return p;
}

const char *relative(const char *root, const char *path) {
    size_t n = strlen(root);
    if (eq(root, "/")) {
        return path + 1;
    }
    if (!strncmp(root, path, n) && (path[n] == '/' || !path[n])) {
        return path + n + (path[n] == '/');
    }
    return path;
}

const char *base(const char *path) {
    const char *p = strrchr(path, '/');
    return p ? p + 1 : path;
}

bool upper(const char *s) {
    for (; *s; s = g_utf8_next_char(s)) {
        if (g_unichar_isupper(g_utf8_get_char(s))) {
            return true;
        }
    }
    return false;
}
