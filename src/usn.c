#include "gpp.h"
#ifdef __CYGWIN__
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <winioctl.h>
#include <sys/cygwin.h>
#include <inttypes.h>

#define SHARING (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
#ifndef FSCTL_READ_UNPRIVILEGED_USN_JOURNAL
#define FSCTL_READ_UNPRIVILEGED_USN_JOURNAL                                                        \
    CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 234, METHOD_NEITHER, FILE_ANY_ACCESS)
#endif

static HANDLE volume_for(const char *root, DWORD *request) {
    WCHAR path[32768], volume[MAX_PATH];
    if (cygwin_conv_path(CCP_POSIX_TO_WIN_W, root, path, sizeof(path)) ||
        !GetVolumePathNameW(path, volume, MAX_PATH) || volume[1] != L':') {
        return INVALID_HANDLE_VALUE;
    }
    WCHAR device[] = L"\\\\.\\C:";
    device[4] = volume[0];
    *request = FSCTL_READ_USN_JOURNAL;
    HANDLE h = CreateFileW(device, GENERIC_READ, SHARING, NULL, OPEN_EXISTING, 0, NULL);
    if (h != INVALID_HANDLE_VALUE) {
        return h;
    }
    *request = FSCTL_READ_UNPRIVILEGED_USN_JOURNAL;
    return CreateFileW(device, 0, SHARING, NULL, OPEN_EXISTING, 0, NULL);
}

static char *parent_path(HANDLE volume, uint64_t id) {
    FILE_ID_DESCRIPTOR desc = {0};
    desc.dwSize = sizeof(desc);
    desc.Type = FileIdType;
    desc.FileId.QuadPart = id;
    HANDLE file = OpenFileById(volume, &desc, 0, SHARING, NULL, FILE_FLAG_BACKUP_SEMANTICS);
    if (file == INVALID_HANDLE_VALUE) {
        return NULL;
    }
    WCHAR path[32768];
    DWORD len = GetFinalPathNameByHandleW(file, path, G_N_ELEMENTS(path), 0);
    CloseHandle(file);
    if (!len || len >= G_N_ELEMENTS(path)) {
        return NULL;
    }
    WCHAR *plain = !wcsncmp(path, L"\\\\?\\", 4) ? path + 4 : path;
    return cygwin_create_path(CCP_WIN_W_TO_POSIX, plain);
}

// Read only USN v2 records. Other versions use wider file IDs and require
// a full rescan. The cursor refers to the instant before reconciliation.
static GHashTable *read_changes(HANDLE volume, DWORD code, Journal *j, int64_t from,
                                const char *root) {
    struct {
        int64_t start;
        DWORD mask, close_only;
        uint64_t timeout, wait, journal;
    } req = {from, 0xffffffff, 0, 0, 0, j->journal};

    g_autoptr(GHashTable) paths = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, NULL);
    g_autoptr(GHashTable) dirs = g_hash_table_new_full(g_int64_hash, g_int64_equal, g_free, free);
    while (req.start < j->next) {
        unsigned char buf[65536];
        DWORD got;
        if (!DeviceIoControl(volume, code, &req, sizeof(req), buf, sizeof(buf), &got, NULL) ||
            got < 8) {
            return NULL;
        }
        int64_t next;
        memcpy(&next, buf, 8);
        if (next <= req.start) {
            return NULL;
        }
        for (size_t p = 8; p < got;) {
            uint32_t length;
            uint16_t version, bytes, offset;
            uint64_t parent;
            if (got - p < 60) {
                return NULL;
            }
            memcpy(&length, buf + p, 4);
            memcpy(&version, buf + p + 4, 2);
            memcpy(&parent, buf + p + 16, 8);
            memcpy(&bytes, buf + p + 56, 2);
            memcpy(&offset, buf + p + 58, 2);
            if (version != 2 || length < 60 || length > got - p || offset + bytes > length ||
                bytes % 2 || offset % 2) {
                return NULL;
            }
            const char *dir = g_hash_table_lookup(dirs, &parent);
            if (!dir) {
                dir = parent_path(volume, parent);
                if (dir) {
                    uint64_t *key = g_new(uint64_t, 1);
                    *key = parent;
                    g_hash_table_insert(dirs, key, (char *)dir);
                }
            }
            if (dir && relative(root, dir) != dir) {
                g_autofree char *name = g_utf16_to_utf8((const gunichar2 *)(buf + p + offset),
                                                        bytes / 2, NULL, NULL, NULL);
                if (!name || !*name || strchr(name, '/') || eq(name, "..")) {
                    return NULL;
                }
                g_hash_table_add(paths, g_build_filename(dir, name, NULL));
            }
            p += length;
        }
        req.start = next;
    }
    return g_steal_pointer(&paths);
}

GHashTable *journal_read(Journal *j, const char *root, int64_t id) {
    DWORD code, got;
    HANDLE volume = volume_for(root, &code);
    if (volume == INVALID_HANDLE_VALUE) {
        return NULL;
    }

    struct {
        uint64_t journal;
        int64_t first, next, lowest, max;
        uint64_t size, delta;
    } state;

    GHashTable *paths = NULL;
    g_autofree char *dir = g_strdup_printf("%s/%" PRId64, cache, id);
    if (DeviceIoControl(volume, FSCTL_QUERY_USN_JOURNAL, NULL, 0, &state, sizeof(state), &got,
                        NULL) &&
        got >= sizeof(state) && !g_mkdir_with_parents(dir, 0700)) {
        j->file = g_build_filename(dir, "usn", NULL);
        j->journal = state.journal;
        j->next = state.next;
        FILE *saved = fopen(j->file, "r");
        if (saved) {
            uint64_t journal;
            int64_t from;
            if (fscanf(saved, "%" SCNu64 " %" SCNd64, &journal, &from) == 2 &&
                journal == j->journal && from >= state.first && from <= j->next) {
                paths = read_changes(volume, code, j, from, root);
            }
            fclose(saved);
        }
    }
    CloseHandle(volume);
    return paths;
}

void journal_save(Journal *j) {
    if (!j->file) {
        return;
    }
    g_autofree char *value = g_strdup_printf("%" PRIu64 " %" PRId64 "\n", j->journal, j->next);
    g_file_set_contents(j->file, value, -1, NULL);
    g_free(j->file);
}
#endif
