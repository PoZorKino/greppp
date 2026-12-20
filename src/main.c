#include "gpp.h"
#include <getopt.h>
#ifdef __CYGWIN__
#include <sys/cygwin.h>
#endif
#ifdef __APPLE__
#include <mach-o/dyld.h>
#endif

static void help(void) {
    puts("gpp 1.0.1 - indexed grep\n"
         "  gpp [options] PATTERN [PATH...]     search files or piped input\n"
         "  gpp replace PATTERN TEXT [PATH...] [--dry-run]   rewrite files atomically\n"
         "  gpp index [DIR] [--full] [--hidden] [--no-ignore] [--mem-mb N] [--max-filesize-mb N]\n"
         "  gpp daemon [DIR...]                 watch indexed folders\n"
         "  gpp list | gpp forget [DIR | --all]\n"
         "  gpp find [WORD...] [--in DIR] [-Epa] [-t f|d|l] [-x EXT,...] [-g GLOB] [--regex]\n"
         "           [--size +10k] [--changed 2h] [-s path|name|size|time] [-rlc] [-n MAX]\n"
         "  gpp du [DIR] [-d DEPTH] [-b] [--apparent] [-n MAX]\n"
         "  gpp fsmonitor --install [--hook] | --uninstall\n\n"
         "Search and replace\n"
         "  -i ignore case   -S smart case   -w whole word   -F fixed strings\n"
         "  -P strict regex  -U multiline    -g GLOB         -t TYPE   -T TYPE to exclude\n"
         "Search\n"
         "  -e PATTERN   -f FILE   -a text   -E ENCODING   --pre COMMAND   -v invert\n"
         "  -n/-N line numbers   -H/-I filenames   -l matching files   -c count   -q quiet\n"
         "  -o only matches   -r TEXT substitute ($1, \x24{name})   -m MAX per file\n"
         "  -A/-B/-C NUM context   --files   --json   --heading   --no-heading\n"
         "  --sort path|modified|none   --color auto|always|never   --no-config   --fresh   "
         "--stats");
    exit(0);
}

static int64_t number(const char *v) {
    char *end;
    errno = 0;
    int64_t n = g_ascii_strtoll(v, &end, 10);
    if (errno || !*v || *end || n < 0) {
        fail("invalid number: %s", v);
    }
    return n;
}

static void read_lines(GPtrArray *a, const char *path, bool config) {
    FILE *f = !config && eq(path, "-") ? stdin : fopen(path, "r");
    if (!f) {
        if (config) {
            return;
        }
        fail("%s: %s", path, strerror(errno));
    }
    if (f == stdin) {
        opt.stdin_used = true;
    }
    char *line = NULL;
    size_t cap = 0;
    while (getline(&line, &cap, f) >= 0) {
        if (config) {
            g_strstrip(line);
        } else {
            line[strcspn(line, "\r\n")] = 0;
        }
        if (!config || (*line && *line != '#')) {
            g_ptr_array_add(a, g_strdup(line));
        }
    }
    if (ferror(f)) {
        fail("error reading %s", path);
    }
    free(line);
    if (f != stdin) {
        fclose(f);
    }
}

enum {
    PRE = 256,
    NO_CONFIG,
    FILES,
    HEADING,
    NO_HEADING,
    JSON,
    FRESH,
    STATS,
    COLOR,
    DRY,
    HIDDEN,
    NO_IGNORE,
    FULL,
    SIZE_MB,
    MEM,
    ALL,
    IN,
    REGEX,
    SIZE,
    CHANGED,
    APPARENT,
    INSTALL,
    UNINSTALL,
    HOOK
};

typedef struct {
    const char *name, *commands;
    int key;
    bool value;
} Flag;

// Keys in the commands column follow the Command enum order in parse().
static const Flag flags[] = {{"help", "srifdlatm", 'h', 0},
                             {"version", "s", 'V', 0},
                             {"regexp", "s", 'e', 1},
                             {"file", "s", 'f', 1},
                             {"text", "s", 'a', 0},
                             {"encoding", "s", 'E', 1},
                             {"pre", "s", PRE, 1},
                             {"sort", "sf", 's', 1},
                             {"no-config", "s", NO_CONFIG, 0},
                             {"ignore-case", "sr", 'i', 0},
                             {"smart-case", "sr", 'S', 0},
                             {"fixed-strings", "sr", 'F', 0},
                             {"word-regexp", "sr", 'w', 0},
                             {"strict-regex", "sr", 'P', 0},
                             {"multiline", "sr", 'U', 0},
                             {"invert-match", "s", 'v', 0},
                             {"files-with-matches", "s", 'l', 0},
                             {"count", "sf", 'c', 0},
                             {"only-matching", "s", 'o', 0},
                             {"quiet", "s", 'q', 0},
                             {"replace", "s", 'r', 1},
                             {"files", "s", FILES, 0},
                             {"max-count", "s", 'm', 1},
                             {"after-context", "s", 'A', 1},
                             {"before-context", "s", 'B', 1},
                             {"context", "s", 'C', 1},
                             {"glob", "srf", 'g', 1},
                             {"type", "srf", 't', 1},
                             {"type-not", "sr", 'T', 1},
                             {"line-number", "s", 'n', 0},
                             {"with-filename", "s", 'H', 0},
                             {"no-filename", "s", 'I', 0},
                             {"no-line-number", "s", 'N', 0},
                             {"heading", "s", HEADING, 0},
                             {"no-heading", "s", NO_HEADING, 0},
                             {"json", "s", JSON, 0},
                             {"fresh", "sfd", FRESH, 0},
                             {"stats", "sfd", STATS, 0},
                             {"color", "srf", COLOR, 1},
                             {"dry-run", "r", DRY, 0},
                             {"hidden", "i", HIDDEN, 0},
                             {"no-ignore", "i", NO_IGNORE, 0},
                             {"full", "i", FULL, 0},
                             {"max-filesize-mb", "i", SIZE_MB, 1},
                             {"mem-mb", "i", MEM, 1},
                             {"all", "a", ALL, 0},
                             {"in", "f", IN, 1},
                             {"everywhere", "f", 'E', 0},
                             {"full-path", "f", 'p', 0},
                             {"regex", "f", REGEX, 0},
                             {"ext", "f", 'x', 1},
                             {"size", "f", SIZE, 1},
                             {"changed", "f", CHANGED, 1},
                             {"reverse", "f", 'r', 0},
                             {"max", "fd", 'n', 1},
                             {"long", "f", 'l', 0},
                             {"absolute", "f", 'a', 0},
                             {"depth", "d", 'd', 1},
                             {"bytes", "d", 'b', 0},
                             {"apparent", "d", APPARENT, 0},
                             {"install", "m", INSTALL, 0},
                             {"uninstall", "m", UNINSTALL, 0},
                             {"hook", "m", HOOK, 0}};

static void parse(int argc, char **argv) {
    struct option options[G_N_ELEMENTS(flags) + 1] = {0};
    char shorts[128] = {0};
    unsigned n = 0, k = 0;
    for (size_t j = 0; j < G_N_ELEMENTS(flags); j++) {
        Flag f = flags[j];
        if (!strchr(f.commands, "srifdlatm"[opt.cmd])) {
            continue;
        }
        options[n++] = (struct option){f.name, f.value, NULL, f.key};
        if (f.key < 256) {
            shorts[k++] = f.key;
            if (f.value) {
                shorts[k++] = ':';
            }
        }
    }
    bool pattern_given = false;
    int c;
    int64_t context = 0;
    while ((c = getopt_long(argc, argv, shorts, options, NULL)) != -1) {
        switch (c) {
        case 'h':
            help();
            break;
        case 'V':
            puts("gpp 1.0.1");
            exit(0);
        case 'e':
            pattern_given = true;
            g_ptr_array_add(opt.patterns, g_strdup(optarg));
            break;
        case 'f':
            pattern_given = true;
            read_lines(opt.patterns, optarg, false);
            break;
        case 'a':
            opt.text = opt.absolute = true;
            break;
        case 'E':
            opt.encoding = optarg;
            opt.everywhere = true;
            break;
        case 's':
            opt.sort = optarg;
            break;
        case 'i':
            opt.icase = true;
            break;
        case 'S':
            opt.smart = true;
            break;
        case 'F':
            opt.fixed = true;
            break;
        case 'w':
            opt.word = true;
            break;
        case 'P':
            opt.strict_regex = true;
            break;
        case 'U':
            opt.multi = true;
            break;
        case 'v':
            opt.invert = true;
            break;
        case 'l':
            opt.files_only = opt.details = true;
            break;
        case 'c':
            opt.count = true;
            break;
        case 'o':
            opt.only = true;
            break;
        case 'q':
            opt.quiet = true;
            break;
        case 'r':
            opt.replacement = optarg;
            opt.reverse = true;
            break;
        case 'm':
            opt.limit = number(optarg);
            break;
        case 'A':
            opt.after = number(optarg);
            break;
        case 'B':
            opt.before = number(optarg);
            break;
        case 'C':
            context = number(optarg);
            break;
        case 'g':
            g_ptr_array_add(opt.globs, optarg);
            break;
        case 't':
            g_ptr_array_add(opt.types, optarg);
            break;
        case 'T':
            g_ptr_array_add(opt.exclude, optarg);
            break;
        case 'n':
            if (opt.cmd == SEARCH) {
                opt.numbers = true;
            } else {
                opt.limit = number(optarg);
            }
            break;
        case 'N':
            opt.numbers = false;
            break;
        case 'H':
            opt.filenames = 1;
            break;
        case 'I':
            opt.filenames = -1;
            break;
        case 'p':
            opt.path = true;
            break;
        case 'x':
            g_ptr_array_add(opt.extensions, optarg);
            break;
        case 'd':
            opt.depth = number(optarg);
            break;
        case 'b':
            opt.bytes = true;
            break;
        case PRE:
            opt.pre = optarg;
            break;
        case NO_CONFIG:
            break;
        case FILES:
            opt.files = true;
            break;
        case HEADING:
            opt.heading = true;
            break;
        case NO_HEADING:
            opt.heading = false;
            break;
        case JSON:
            opt.json = true;
            break;
        case FRESH:
            opt.fresh = true;
            break;
        case STATS:
            opt.stats = true;
            break;
        case COLOR:
            if (eq(optarg, "auto")) {
                opt.color = isatty(1);
            } else if (eq(optarg, "always") || eq(optarg, "never")) {
                opt.color = eq(optarg, "always");
            } else {
                fail("invalid color");
            }
            break;
        case DRY:
            opt.dry = true;
            break;
        case HIDDEN:
            opt.hidden = true;
            break;
        case NO_IGNORE:
            opt.no_ignore = true;
            break;
        case FULL:
            opt.full = true;
            break;
        case SIZE_MB:
            opt.maxsize = MIN(number(optarg), INT64_MAX >> 20) << 20;
            break;
        case MEM:
            opt.memory = number(optarg);
            break;
        case ALL:
            opt.all = true;
            break;
        case IN:
            opt.dir = optarg;
            break;
        case REGEX:
            opt.regex = true;
            break;
        case SIZE:
            opt.size = optarg;
            break;
        case CHANGED:
            opt.changed = optarg;
            break;
        case APPARENT:
            opt.apparent = true;
            break;
        case INSTALL:
            opt.install = true;
            break;
        case UNINSTALL:
            opt.uninstall = true;
            break;
        case HOOK:
            opt.hook = true;
            break;
        default:
            exit(2);
        }
    }
    if (opt.before < 0) {
        opt.before = context;
    }
    if (opt.after < 0) {
        opt.after = context;
    }
    if ((opt.cmd == SEARCH && !opt.files && !pattern_given) || opt.cmd == REPLACE) {
        if (optind >= argc) {
            fail("missing pattern (see gpp --help)");
        }
        g_ptr_array_add(opt.patterns, g_strdup(argv[optind++]));
    }
    if (opt.cmd == REPLACE) {
        if (optind >= argc) {
            fail("missing replacement");
        }
        opt.replacement = argv[optind++];
    }
    for (; optind < argc; optind++) {
        g_ptr_array_add(opt.paths, argv[optind]);
    }
    if (opt.cmd == INDEX || opt.cmd == FORGET || opt.cmd == DU) {
        if (opt.paths->len > 1) {
            fail("expected one directory");
        }
        if (opt.paths->len) {
            opt.dir = item(opt.paths, 0);
        }
    }
}

int main(int argc, char **argv) {
    static const char *commands[] = {"",     "replace", "index",  "find",     "du",
                                     "list", "forget",  "daemon", "fsmonitor"};
    if (argc > 1) {
        for (size_t i = 1; i < G_N_ELEMENTS(commands); i++) {
            if (eq(argv[1], commands[i])) {
                opt.cmd = i;
                argc--;
                argv++;
                break;
            }
        }
    }
    opt.dir = ".";
    opt.depth = 1;
    opt.limit = INT64_MAX;
    opt.before = opt.after = -1;
    opt.memory = 256;
    opt.maxsize = 256LL << 20;
    opt.numbers = opt.heading = opt.color = isatty(1);
    // Indexed paths are canonical, even when the shell's PWD is a symlink.
    cwd = canonical(".");
#ifdef __APPLE__
    uint32_t len = 0;
    _NSGetExecutablePath(NULL, &len);
    exe = g_malloc(len);
    _NSGetExecutablePath(exe, &len);
#else
    exe = g_file_read_link("/proc/self/exe", NULL);
#endif
    if (!exe) {
        exe = g_find_program_in_path("gpp");
    }
    const char *env = getenv("GPP_INDEX_DIR");
#ifdef __CYGWIN__
    const char *local = getenv("LOCALAPPDATA");
    g_autofree char *win_cache = local ? g_strconcat(local, "\\gpp", NULL) : NULL;
    if (!env) {
        env = win_cache;
    }
    g_autofree char *converted = env && g_ascii_isalpha(*env) && env[1] == ':'
                                     ? cygwin_create_path(CCP_WIN_A_TO_POSIX, env)
                                     : NULL;
    if (converted) {
        env = converted;
    }
#endif
    cache = env ? g_canonicalize_filename(env, cwd)
                : g_build_filename(g_get_user_cache_dir(), "gpp", NULL);
    opt.patterns = g_ptr_array_new_with_free_func(g_free);
    opt.paths = g_ptr_array_new();
    opt.types = g_ptr_array_new();
    opt.exclude = g_ptr_array_new();
    opt.globs = g_ptr_array_new();
    opt.extensions = g_ptr_array_new();
    g_autoptr(GPtrArray) args = g_ptr_array_new_with_free_func(g_free);
    g_ptr_array_add(args, g_strdup(argv[0]));
    if (opt.cmd == SEARCH && !g_strv_contains((const gchar *const *)argv, "--no-config")) {
        g_autofree char *config = g_build_filename(g_get_user_config_dir(), "gpp", "config", NULL);
        read_lines(args, getenv("GPP_CONFIG_PATH") ? getenv("GPP_CONFIG_PATH") : config, true);
    }
    for (int i = 1; i < argc; i++) {
        g_ptr_array_add(args, g_strdup(argv[i]));
    }
    g_ptr_array_add(args, NULL);
    parse(args->len - 1, (char **)args->pdata);
    int rc;
    switch (opt.cmd) {
    case SEARCH:
    case REPLACE:
        rc = search();
        break;
    case FIND:
    case DU:
        rc = names();
        break;
    case DAEMON:
        return daemon_run();
    case FSM:
        rc = monitor();
        break;
    default:
        rc = manage();
    }
    if (db) {
        sqlite3_close(db);
    }
    g_ptr_array_unref(opt.patterns);
    g_ptr_array_unref(opt.paths);
    g_ptr_array_unref(opt.types);
    g_ptr_array_unref(opt.exclude);
    g_ptr_array_unref(opt.globs);
    g_ptr_array_unref(opt.extensions);
    g_free(cache);
    g_free(cwd);
    g_free(exe);
    return fflush(stdout) ? 2 : rc;
}
