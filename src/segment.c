#include "segment.h"
#include <inttypes.h>

enum { KEYS = 65536, GROUP = 64, BLOCK = 16384, STRIPE = 1024 };

#define MAGIC UINT64_C(0x4750504944583035)

typedef struct {
    uint64_t magic, strings;
    uint32_t count, blocks, width, groups;
} Header;

static char *filename(int64_t id) {
    return g_strdup_printf("%s/v3-seg-%" PRId64 ".gpi", cache, id);
}

static void release(void *p) {
    Segment *s = p;
    g_mapped_file_unref(s->map);
    g_free(s);
}

static void corrupt(void) {
    fail("invalid index segment, run gpp index --full");
}

static Segment *open_segment(int64_t id) {
    g_autofree char *file = filename(id);
    GMappedFile *map = g_mapped_file_new(file, false, NULL);
    if (!map) {
        return NULL;
    }
    size_t len = g_mapped_file_get_length(map);
    const Header *h = (void *)g_mapped_file_get_contents(map);
    if (len < sizeof(*h) || h->magic != MAGIC || !h->width || h->width > BLOCK ||
        (h->blocks && h->blocks != (h->count + (uint64_t)h->width - 1) / h->width)) {
        corrupt();
    }
    size_t directory = sizeof(*h) + ((size_t)h->blocks + 1) * sizeof(uint64_t);
    size_t start = directory + (size_t)h->count * sizeof(Doc);
    if (start > len || h->strings > len - start) {
        corrupt();
    }
    Segment *s = g_new0(Segment, 1);
    s->map = map;
    s->count = h->count;
    s->width = h->width;
    s->blocks = h->blocks ? (const uint64_t *)(h + 1) : NULL;
    s->docs = (const Doc *)((const char *)h + directory);
    s->strings = (const char *)h + start;
    s->bytes = h->strings;
    if (!h->blocks) {
        size_t pos = (start + h->strings + 7) & ~(size_t)7;
        size_t table = ((size_t)h->count + 63) / 64 * 32 * 8;
        if (pos > len || table > len - pos) {
            corrupt();
        }
        s->letters = (const void *)((const char *)h + pos);
        if (h->groups > (len - pos - table) / sizeof(Usage)) {
            corrupt();
        }
        s->groups = h->groups;
        s->usage = (const void *)((const char *)h + pos + table);
    }
    if (s->bytes && s->strings[s->bytes - 1]) {
        corrupt();
    }
    return s;
}

GPtrArray *segments(int64_t root) {
    GPtrArray *list = g_ptr_array_new_with_free_func(release);
    // A concurrent compaction can unlink a file between the SELECT and
    // mmap. Once mapped, the old inode remains valid for the whole query.
    for (int retry = 0; retry < 3; retry++) {
        sqlite3_stmt *q = prepare("SELECT id FROM segments WHERE root=? ORDER BY id DESC");
        sqlite3_bind_int64(q, 1, root);
        bool ok = true;
        while (step(q)) {
            Segment *s = open_segment(SQLINT(q, 0));
            if (!s) {
                ok = false;
                break;
            }
            g_ptr_array_add(list, s);
        }
        sqlite3_finalize(q);
        if (ok) {
            return list;
        }
        g_ptr_array_set_size(list, 0);
    }
    fail("missing index segment, run gpp index --full");
}

void discard_segments(int64_t root) {
    sqlite3_stmt *q = prepare("DELETE FROM segments WHERE root=?");
    sqlite3_bind_int64(q, 1, root);
    step(q);
    sqlite3_finalize(q);
}

void clean_segments(void) {
    sqlite3_stmt *q = prepare("SELECT id FROM trash");
    while (step(q)) {
        g_autofree char *file = filename(SQLINT(q, 0));
        unlink(file);
    }
    sqlite3_finalize(q);
    sql("DELETE FROM trash");
}

const char *doc_path(const Segment *s, unsigned i) {
    uint32_t off = s->docs[i].offset;
    if (off >= s->bytes) {
        corrupt();
    }
    return s->strings + off;
}

unsigned lower_bound(const Segment *s, const char *path) {
    unsigned lo = 0, hi = s->count;
    while (lo < hi) {
        unsigned mid = lo + (hi - lo) / 2;
        if (strcmp(doc_path(s, mid), path) < 0) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    return lo;
}

// Fold ASCII in one operation. Extra collisions for punctuation are safe:
// the matcher always verifies the result against the original bytes.
// Subdivide each trigram by two bits of preceding context. Short queries
// union all four lanes, longer literals can test the more selective lane.
static inline unsigned key(uint64_t window) {
    uint32_t tri = ((uint32_t)window & 0xffffffu) | 0x202020u;
    // Reuse a single lane for windows containing spaces, quotes and other low ASCII bytes.
    if (((tri - 0x282828u) & ~tri & 0x808080u)) {
        return (tri * 2654435761u) >> 20;
    }
    unsigned context = ((window >> 24) & 65535u) | 0x2020u;
    return ((tri * 2654435761u) >> 16 & ~3u) | ((context * 2654435761u) >> 30);
}

typedef struct {
    Entry *entries;
    unsigned count, words, bins;
    int64_t limit;
    uint64_t *matrix;
    uint64_t unfiltered[BLOCK / GROUP];
    uint64_t binary[BLOCK / GROUP];
    GByteArray *parts[KEYS / STRIPE];
    uint32_t *offsets;
} Batch;

static void index_group(unsigned group, void *arg) {
    Batch *b = arg;
    uint64_t *row = b->matrix + (size_t)group * b->bins;
    unsigned char buf[65536];
    for (unsigned i = group * GROUP; i < MIN(b->count, (group + 1) * GROUP); i++) {
        Entry *e = b->entries + i;
        uint64_t bit = UINT64_C(1) << (i % GROUP);
        if (!e->doc.kind) {
            continue;
        }
        int fd = e->doc.size <= b->limit
                     ? open(e->path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK)
                     : -1;
        if (fd < 0) {
            b->unfiltered[group] |= bit;
            continue;
        }
        uint64_t tri = 0;
        int64_t total = 0;
        ssize_t n;
        while ((n = read(fd, buf, sizeof(buf))) > 0) {
            if (!total && n >= 2 &&
                ((buf[0] == 255 && buf[1] == 254) || (buf[0] == 254 && buf[1] == 255))) {
                b->unfiltered[group] |= bit;
                break;
            }
            if (!total && memchr(buf, 0, MIN(n, 8192))) {
                b->binary[group] |= bit;
                break;
            }
            // Unicode simple case folding can turn a long s or Kelvin sign
            // into an ASCII letter. Retain those files unconditionally.
            if (memchr(buf, 0xc5, n) || memchr(buf, 0xe2, n)) {
                for (ssize_t j = 0; j < n; j++) {
                    if ((buf[j] == 0xc5 && (j + 1 == n || buf[j + 1] == 0xbf)) ||
                        (buf[j] == 0xe2 &&
                         (j + 2 >= n || (buf[j + 1] == 0x84 && buf[j + 2] == 0xaa)))) {
                        b->unfiltered[group] |= bit;
                        break;
                    }
                }
            }
            for (ssize_t j = 0; j < n; j++) {
                tri = (tri << 8) | buf[j];
                row[key(tri) & (b->bins - 1)] |= bit;
            }
            total += n;
        }
        if (n < 0 || (!n && total != e->doc.size)) {
            b->unfiltered[group] |= bit;
        }
        close(fd);
    }
}

// Transpose groups of 64 files into posting lists. Store sparse lists as
// gaps between successive document numbers. Every gap fits in 14 bits.
// Use a bitmap instead when the byte stream would reach bitmap length.
static void encode(unsigned stripe, void *arg) {
    Batch *b = arg;
    GByteArray *part = b->parts[stripe] = g_byte_array_sized_new(STRIPE * 64);
    uint64_t words[BLOCK / GROUP];
    unsigned char gaps[BLOCK / 8 + 1];
    unsigned width = b->words * sizeof(uint64_t);
    for (unsigned k = stripe * STRIPE; k < (stripe + 1) * STRIPE; k++) {
        b->offsets[k] = part->len;
        unsigned bytes = 0, previous = 0;
        for (unsigned j = 0; j < b->words; j++) {
            uint64_t bits = words[j] = b->matrix[(size_t)j * b->bins + k];
            while (bits && bytes < width) {
                unsigned id = j * GROUP + __builtin_ctzll(bits);
                unsigned gap = id - previous;
                if (gap >= 128) {
                    gaps[bytes++] = (gap & 127) | 128;
                }
                gaps[bytes++] = gap >= 128 ? gap >> 7 : gap;
                previous = id;
                bits &= bits - 1;
            }
        }
        if (bytes >= width) {
            g_byte_array_append(part, (void *)words, width);
        } else if (bytes) {
            g_byte_array_append(part, gaps, bytes);
        }
    }
}

static void write_bytes(FILE *f, const void *data, size_t n) {
    if (n && fwrite(data, 1, n, f) != n) {
        fail("writing index: %s", strerror(errno));
    }
}

static unsigned bins_for(unsigned count) {
    return count < 128 ? 4096 : KEYS;
}

static void write_block(FILE *f, Entry *entries, unsigned count, int64_t limit) {
    Batch b = {.entries = entries,
               .count = count,
               .words = (count + 63) / 64,
               .limit = limit,
               .bins = bins_for(count)};
    b.matrix = g_new0(uint64_t, b.words *b.bins);
    b.offsets = g_new(uint32_t, b.bins + 1);
    parallel_for(b.words, index_group, &b);
    parallel_for(b.bins / STRIPE, encode, &b);
    g_free(b.matrix);
    unsigned bytes = 0;
    for (unsigned j = 0; j < b.bins / STRIPE; j++) {
        for (unsigned k = j * STRIPE; k < (j + 1) * STRIPE; k++) {
            b.offsets[k] += bytes;
        }
        bytes += b.parts[j]->len;
    }
    b.offsets[b.bins] = bytes;
    write_bytes(f, b.unfiltered, b.words * 8);
    write_bytes(f, b.binary, b.words * 8);
    write_bytes(f, b.offsets, (b.bins + 1) * 4);
    g_free(b.offsets);
    for (unsigned j = 0; j < b.bins / STRIPE; j++) {
        write_bytes(f, b.parts[j]->data, b.parts[j]->len);
        g_byte_array_unref(b.parts[j]);
    }
    uint64_t pad = 0;
    write_bytes(f, &pad, (-ftello(f)) & 7);
}

// Summarize contiguous top-level path components in a complete names
// snapshot. Hard links need deduplication, so retain the ordinary scan
// for such trees and for snapshots containing deletion records.
static GArray *usage_groups(int64_t root, Entry *e, unsigned count) {
    g_autofree char *path = root_path(root);
    size_t skip = strlen(path) + !eq(path, "/");
    GArray *groups = g_array_new(false, false, sizeof(Usage));
    const char *last = NULL;
    size_t len = 0;
    for (unsigned i = 0; i < count; i++) {
        const Doc *d = &e[i].doc;
        if (!d->kind || (d->kind != 'd' && d->ino)) {
            g_array_set_size(groups, 0);
            break;
        }
        const char *rel = e[i].path + skip;
        if (!last || strncmp(last, rel, len) || rel[len] != '/') {
            last = rel;
            len = strcspn(rel, "/");
            Usage group = {.first = i};
            g_array_append_val(groups, group);
        }
        Usage *g = &g_array_index(groups, Usage, groups->len - 1);
        g->alloc += d->alloc;
        if (d->kind != 'd') {
            g->apparent += d->size;
        }
        g->count++;
    }
    return groups;
}

void write_segment(int64_t root, GArray *entries, bool names, int64_t limit) {
    if (!entries->len) {
        return;
    }
    sqlite3_stmt *s = prepare("INSERT INTO segments(root) VALUES(?)");
    sqlite3_bind_int64(s, 1, root);
    step(s);
    sqlite3_finalize(s);
    g_autofree char *file = filename(sqlite3_last_insert_rowid(db));
    g_autofree char *tmp = g_strconcat(file, ".XXXXXX", NULL);
    int fd = g_mkstemp(tmp);
    FILE *f = fd < 0 ? NULL : fdopen(fd, "wb");
    if (!f) {
        fail("%s: %s", file, strerror(errno));
    }
    Entry *e = (Entry *)entries->data;
    Header h = {.magic = MAGIC, .count = entries->len, .width = BLOCK};
    // The transposed matrix and its encoded output use at most 16 KiB
    // per document. Shrink batches when --mem-mb requests a lower budget.
    while (h.width > 64 && h.width / 64 > opt.memory) {
        h.width /= 2;
    }
    if (!names) {
        h.blocks = ((uint64_t)h.count + h.width - 1) / h.width;
    }
    g_autofree uint64_t *offsets = g_new0(uint64_t, h.blocks + 1);
    for (unsigned i = 0; i < h.count; i++) {
        e[i].doc.offset = h.strings;
        h.strings += strlen(e[i].path) + 1;
        if (h.strings > UINT32_MAX) {
            fail("index path table too large");
        }
    }
    g_autoptr(GArray) groups = names ? usage_groups(root, e, h.count) : NULL;
    if (groups) {
        h.groups = groups->len;
    }
    write_bytes(f, &h, sizeof(h));
    write_bytes(f, offsets, (h.blocks + 1) * 8);
    for (unsigned i = 0; i < h.count; i++) {
        write_bytes(f, &e[i].doc, sizeof(Doc));
    }
    for (unsigned i = 0; i < h.count; i++) {
        write_bytes(f, e[i].path, strlen(e[i].path) + 1);
    }
    uint64_t pad = 0;
    write_bytes(f, &pad, (-ftello(f)) & 7);
    if (names) {
        unsigned words = (h.count + 63) / 64;
        g_autofree uint64_t *table = g_new0(uint64_t, 32 * words);
        for (unsigned i = 0; i < h.count; i++) {
            uint32_t mask = letters(base(e[i].path));
            while (mask) {
                table[__builtin_ctz(mask) * words + i / 64] |= UINT64_C(1) << (i % 64);
                mask &= mask - 1;
            }
        }
        write_bytes(f, table, 32 * words * 8);
        write_bytes(f, groups->data, groups->len * sizeof(Usage));
    }
    for (unsigned i = 0; i < h.blocks; i++) {
        offsets[i] = ftello(f);
        write_block(f, e + i * h.width, MIN(h.width, h.count - i * h.width), limit);
    }
    offsets[h.blocks] = ftello(f);
    if (fseeko(f, sizeof(h), SEEK_SET)) {
        fail("seek: %s", strerror(errno));
    }
    write_bytes(f, offsets, (h.blocks + 1) * 8);
    if (fflush(f) || fsync(fileno(f)) || fclose(f)) {
        fail("committing index: %s", strerror(errno));
    }
    if (rename(tmp, file)) {
        fail("%s: %s", file, strerror(errno));
    }
}

static void query_block(Segment *s, unsigned block, unsigned count, char **needles,
                        uint64_t *hits) {
    unsigned words = (count + 63) / 64, bins = bins_for(count);
    uint64_t start = s->blocks[block], end = s->blocks[block + 1];
    size_t header = words * 16 + (bins + 1) * 4;
    if (end > g_mapped_file_get_length(s->map) || start > end || end - start < header ||
        start % 8) {
        corrupt();
    }
    const uint64_t *always = (const void *)(g_mapped_file_get_contents(s->map) + start);
    const uint64_t *binary = always + words;
    const uint32_t *offset = (const void *)(binary + words);
    const unsigned char *payload = (const void *)(offset + bins + 1);
    for (unsigned j = 0; j < words; j++) {
        hits[j] = always[j] | (opt.text ? binary[j] : 0);
    }
    for (char **p = needles; *p; p++) {
        uint64_t mask[BLOCK / GROUP];
        memset(mask, 255, words * 8);
        uint64_t tri = 0;
        for (unsigned i = 0; (*p)[i]; i++) {
            tri = (tri << 8) | (unsigned char)(*p)[i];
            if (i < 2) {
                continue;
            }
            if (i < 4 && (*p)[i + 1]) {
                continue;
            }
            unsigned lanes = i < 4 ? 4 : 1;
            unsigned first = key(tri) & (bins - 1) & ~(lanes - 1);
            uint64_t found[BLOCK / GROUP] = {0};
            for (unsigned k = first; k < first + lanes; k++) {
                unsigned a = offset[k], b = offset[k + 1];
                if (b < a || b > end - start - header || b - a > words * 8) {
                    corrupt();
                }
                if (b - a == words * 8) {
                    for (unsigned j = 0; j < words; j++) {
                        uint64_t bits;
                        memcpy(&bits, payload + a + 8 * j, 8);
                        found[j] |= bits;
                    }
                } else {
                    unsigned id = 0;
                    for (unsigned t = a; t < b;) {
                        unsigned gap = payload[t++];
                        if (gap & 128) {
                            if (t == b) {
                                corrupt();
                            }
                            gap = (gap & 127) + (payload[t++] << 7);
                        }
                        id += gap;
                        if (id >= count) {
                            corrupt();
                        }
                        found[id / 64] |= UINT64_C(1) << (id % 64);
                    }
                }
            }
            uint64_t any = 0;
            for (unsigned j = 0; j < words; j++) {
                any |= (mask[j] &= found[j]);
            }
            if (!any) {
                break;
            }
        }
        for (unsigned j = 0; j < words; j++) {
            hits[j] |= mask[j];
        }
    }
}

void select_files(GPtrArray *list, const char *path, Literals literals, GPtrArray *files,
                  PublishFiles publish, void *data) {
    g_autoptr(GHashTable) shadow = g_hash_table_new(g_str_hash, g_str_equal);
    each (i, list) {
        Segment *s = g_ptr_array_index(list, i);
        for (unsigned start = 0; start < s->count; start += s->width) {
            unsigned count = MIN(s->width, s->count - start);
            uint64_t hits[BLOCK / GROUP];
            if (literals.alternatives && s->blocks) {
                query_block(s, start / s->width, count, literals.alternatives, hits);
                if (literals.required) {
                    char *extra[] = {literals.required, NULL};
                    uint64_t other[BLOCK / GROUP];
                    query_block(s, start / s->width, count, extra, other);
                    for (unsigned j = 0; j * GROUP < count; j++) {
                        hits[j] &= other[j];
                    }
                }
            } else {
                memset(hits, 255, sizeof(hits));
            }
            for (unsigned w = 0; w * 64 < count; w++) {
                for (uint64_t bits = hits[w]; bits; bits &= bits - 1) {
                    unsigned j = start + w * 64 + __builtin_ctzll(bits);
                    if (j >= s->count || !s->docs[j].kind) {
                        continue;
                    }
                    const char *file = doc_path(s, j), *rel = relative(path, file);
                    if (rel == file || !*rel || (i && g_hash_table_contains(shadow, file)) ||
                        !allowed(rel)) {
                        continue;
                    }
                    g_ptr_array_add(files, g_strdup(file));
                }
            }
            if (publish && files->len >= 64) {
                publish(files, data);
            }
        }
        if (i + 1 < list->len) {
            for (unsigned j = 0; j < s->count; j++) {
                g_hash_table_add(shadow, (void *)doc_path(s, j));
            }
        }
    }
}
