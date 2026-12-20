#include "rx_internal.h"
#include <pthread.h>
#include <stdatomic.h>

// Keep the worker scratch areas (including lazy DFA states) across
// successive batches of the same expression. No line data is retained.
typedef struct {
    pthread_t thread;
    RxBatch *batch;
    RxScratch *scratch;
} Worker;

enum { MAX_WORKERS = 32, BLOCKS = MAX_WORKERS * 16 };

struct RxBatch {
    GMutex mutex;
    GCond start, done;
    atomic_uint generation;
    bool stop;
    unsigned threads, active;
    Worker workers[MAX_WORKERS - 1];
    const RxLine *lines;
    unsigned *out, count, width;
    atomic_uint next;
    unsigned hits[BLOCKS];
};

static void consume(RxBatch *b, RxScratch *s) {
    for (;;) {
        unsigned block = atomic_fetch_add_explicit(&b->next, 1, memory_order_relaxed);
        if (block >= (b->count - 1) / b->width + 1) {
            return;
        }
        unsigned first = block * b->width;
        unsigned end = first + MIN(b->width, b->count - first);
        b->hits[block] = rx_collect(s, b->lines, first, end, b->out + first);
    }
}

static void *run(void *arg) {
    Worker *worker = arg;
    RxBatch *b = worker->batch;
    unsigned last = 0;
    for (;;) {
        g_mutex_lock(&b->mutex);
        while (b->generation == last && !b->stop) {
            g_cond_wait(&b->start, &b->mutex);
        }
        if (b->stop) {
            g_mutex_unlock(&b->mutex);
            return NULL;
        }
        last = b->generation;
        if (!b->lines || b->next > (b->count - 1) / b->width) {
            g_mutex_unlock(&b->mutex);
            continue;
        }
        b->active++;
        g_mutex_unlock(&b->mutex);
        consume(b, worker->scratch);
        g_mutex_lock(&b->mutex);
        if (!--b->active) {
            g_cond_signal(&b->done);
        }
        g_mutex_unlock(&b->mutex);
        // Stay ready briefly for the next block of a streaming search.
        // Idle workers sleep once this bounded wait expires.
        for (unsigned spin = 0;
             spin < 2048 && atomic_load_explicit(&b->generation, memory_order_acquire) == last;
             spin++) {
#if defined(__x86_64__) || defined(__i386__)
            __builtin_ia32_pause();
#endif
        }
    }
}

static RxBatch *create_batch(const Rx *rx) {
    RxBatch *b = g_new0(RxBatch, 1);
    atomic_init(&b->next, 0);
    atomic_init(&b->generation, 0);
    g_mutex_init(&b->mutex);
    g_cond_init(&b->start);
    g_cond_init(&b->done);
    unsigned n = MIN(workers(), MAX_WORKERS);
    for (unsigned i = 1; i < n; i++) {
        Worker *worker = b->workers + b->threads;
        worker->batch = b;
        worker->scratch = rx_worker(rx);
        if (pthread_create(&worker->thread, NULL, run, worker)) {
            rx_release(worker->scratch);
            break;
        }
        b->threads++;
    }
    return b;
}

void rx_batch_free(RxBatch *b) {
    if (!b) {
        return;
    }
    g_mutex_lock(&b->mutex);
    b->stop = true;
    g_cond_broadcast(&b->start);
    g_mutex_unlock(&b->mutex);
    for (unsigned i = 0; i < b->threads; i++) {
        pthread_join(b->workers[i].thread, NULL);
        rx_release(b->workers[i].scratch);
    }
    g_cond_clear(&b->done);
    g_cond_clear(&b->start);
    g_mutex_clear(&b->mutex);
    g_free(b);
}

unsigned rx_select(RxScratch *s, const RxLine *lines, unsigned count, unsigned *out) {
    if (count < 4096) {
        return rx_collect(s, lines, 0, count, out);
    }
    if (!s->batch) {
        s->batch = create_batch(s->rx);
    }
    RxBatch *b = s->batch;
    if (!b->threads) {
        return rx_collect(s, lines, 0, count, out);
    }
    g_mutex_lock(&b->mutex);
    b->lines = lines;
    b->out = out;
    b->count = count;
    b->width = 1 + (count - 1) / ((b->threads + 1) * 8);
    b->next = 0;
    b->generation++;
    g_cond_broadcast(&b->start);
    g_mutex_unlock(&b->mutex);
    consume(b, s);
    g_mutex_lock(&b->mutex);
    while (b->active) {
        g_cond_wait(&b->done, &b->mutex);
    }
    b->lines = NULL;
    b->out = NULL;
    g_mutex_unlock(&b->mutex);
    // Each block writes into its own disjoint region, so compacting
    // from left to right never overwrites an unread result.
    unsigned used = 0;
    for (unsigned i = 0; i <= (count - 1) / b->width; i++) {
        if (!b->hits[i]) {
            continue;
        }
        unsigned first = i * b->width;
        if (used != first) {
            memmove(out + used, out + first, b->hits[i] * sizeof(*out));
        }
        used += b->hits[i];
    }
    return used;
}
