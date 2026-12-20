#include "match.h"
#include <inttypes.h>

static bool commit_file(const char *path, GString *out, struct stat *before) {
    g_autofree char *dir = g_path_get_dirname(path);
    g_autofree char *tmp = g_build_filename(dir, ".gpp-XXXXXX", NULL);
    int fd = g_mkstemp(tmp);
    if (fd < 0) {
        return false;
    }
    size_t off = 0;
    while (off < out->len) {
        ssize_t n = write(fd, out->str + off, out->len - off);
        if (n < 0 && errno == EINTR) {
            continue;
        }
        if (n <= 0) {
            break;
        }
        off += n;
    }
    bool ok = off == out->len && !fchmod(fd, before->st_mode & 0777) && !fsync(fd);
    if (close(fd)) {
        ok = false;
    }
    struct stat now;
    if (ok) {
        ok = !lstat(path, &now) && now.st_dev == before->st_dev && now.st_ino == before->st_ino &&
             now.st_size == before->st_size && now.st_ctime == before->st_ctime &&
             CHANGE_TIME(&now).tv_nsec == CHANGE_TIME(before).tv_nsec;
        if (!ok) {
            errno = EAGAIN;
        }
    }
    if (ok && !rename(tmp, path)) {
        return true;
    }
    int err = errno;
    unlink(tmp);
    errno = err;
    return false;
}

bool rewrite(Matcher *m, const char *path, const char *data, size_t len, struct stat *original,
             int64_t *total) {
    if (memchr(data, 0, MIN(len, 8192))) {
        return true;
    }
    g_autoptr(GString) out = g_string_sized_new(len);
    g_autoptr(GArray) hits = g_array_new(false, false, sizeof(Match));
    const char *shown = relative(cwd, path);
    int64_t changes = 0;
    size_t off = 0, line = 0;
    bool skip = filter_safe(&m->filter, data, len);
    while (off < len || (opt.multi && !line)) {
        if (skip) {
            unsigned skipped = 0;
            const char *candidate =
                next_line(&m->filter, data + off, len - off, opt.dry ? &skipped : NULL);
            if (!candidate) {
                if (changes) {
                    g_string_append_len(out, data + off, len - off);
                }
                break;
            }
            line += skipped;
            g_string_append_len(out, data + off, candidate - (data + off));
            off = candidate - data;
        }
        line++;
        const char *nl = opt.multi ? NULL : memchr(data + off, '\n', len - off);
        size_t end = nl ? (size_t)(nl - data) : len;
        matches(m, hits, data + off, end - off, 0, false);
        size_t start = out->len, last = 0;
        for (guint i = 0; i < hits->len; i++) {
            Match hit = g_array_index(hits, Match, i);
            g_string_append_len(out, data + off + last, hit.start - last);
            g_string_append_len(out, hit.replacement->str, hit.replacement->len);
            g_string_free(hit.replacement, true);
            last = hit.end;
        }
        g_string_append_len(out, data + off + last, end - off - last);
        if (out->len - start != end - off || memcmp(out->str + start, data + off, end - off)) {
            if (opt.dry && !opt.multi) {
                if (!changes) {
                    puts(shown);
                }
                printf("%zu: %s- ", line, opt.color ? "\033[31m" : "");
                fwrite(data + off, 1, end - off, stdout);
                printf("%s\n%zu: %s+ ", opt.color ? "\033[0m" : "", line,
                       opt.color ? "\033[32m" : "");
                fwrite(out->str + start, 1, out->len - start, stdout);
                puts(opt.color ? "\033[0m" : "");
            }
            changes += hits->len;
        }
        g_array_set_size(hits, 0);
        if (nl) {
            g_string_append_c(out, '\n');
        }
        off = end + 1;
    }
    if (!changes) {
        return true;
    }
    if (!opt.dry && !commit_file(path, out, original)) {
        fprintf(stderr, "gpp: %s: %s\n", path, strerror(errno));
        return false;
    }
    if (opt.dry && !opt.multi) {
        putchar('\n');
    } else {
        printf("%s: %" PRId64 "\n", shown, changes);
    }
    *total += changes;
    return true;
}
