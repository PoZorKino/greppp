PREFIX ?= /usr/local
PKGS = glib-2.0 sqlite3
CPPFLAGS += -D_GNU_SOURCE -D_FILE_OFFSET_BITS=64 $(shell pkg-config --cflags $(PKGS))
CFLAGS ?= -O3 -g
CFLAGS += -std=c11 -Wall -Wextra -Wpedantic
# Linux defaults to static PIE to reduce startup overhead for short CLI runs.
FAST_LINK ?= $(if $(filter Linux,$(shell uname -s)),1,0)
ifeq ($(FAST_LINK),1)
CFLAGS += -fPIE
LDFLAGS += -static-pie
LDLIBS += $(shell pkg-config --libs glib-2.0) $(shell pkg-config --static --libs sqlite3) -ldl
else
LDLIBS += $(shell pkg-config --libs $(PKGS))
endif
LDLIBS += -pthread
BIN = target/release/gpp
OBJ = $(patsubst src/%.c,target/c/%.o,$(wildcard src/*.c))

RX_OBJ = target/c/rx_batch.o target/c/rx_parse.o target/c/rx_class.o target/c/rx_exec.o target/c/rx_probe.o

all: $(BIN)

$(BIN): $(OBJ)
	mkdir -p $(@D)
	$(CC) $(LDFLAGS) -o $@ $^ $(LDLIBS)

# Changing the link mode also changes how each object is compiled.
target/c/link-mode: FORCE
	@mkdir -p $(@D)
	@test "$$(cat $@ 2>/dev/null)" = "$(FAST_LINK)" || echo "$(FAST_LINK)" > $@

target/c/%.o: src/%.c src/gpp.h src/match.h src/regex.h target/c/link-mode
	mkdir -p $(@D)
	$(CC) $(CPPFLAGS) $(CFLAGS) -c $< -o $@

target/c/walk.o: src/types.inc
target/c/rx_class.o: src/unicode.inc
$(RX_OBJ): src/rx_internal.h
target/c/segment.o target/c/index.o target/c/names.o: src/segment.h

target/release/regex-test: tests/regex.c $(RX_OBJ) target/c/common.o
	mkdir -p $(@D)
	$(CC) $(CPPFLAGS) $(CFLAGS) -Isrc $(LDFLAGS) -o $@ $^ $(LDLIBS)

check: all target/release/regex-test
	target/release/regex-test tools/matcher-bench/*.txt
	sh tests/index.sh </dev/null
	python3 tests/fast.py
	sh tests/e2e.sh </dev/null
	sh tests/names-live.sh </dev/null
	sh tests/regress.sh </dev/null
	python3 tests/fuzz.py
	python3 tools/matcher-bench/stress.py

target/release/matcher-bench: tools/matcher-bench/main.c target/c/match.o target/c/filter.o target/c/common.o $(RX_OBJ)
	mkdir -p $(@D)
	$(CC) $(CPPFLAGS) $(CFLAGS) -Isrc $(LDFLAGS) -o $@ $^ $(LDLIBS)

install: all
	install -d $(DESTDIR)$(PREFIX)/bin
	install -m755 $(BIN) $(DESTDIR)$(PREFIX)/bin/gpp

clean:
	rm -f $(OBJ) $(BIN) target/release/matcher-bench target/release/regex-test target/c/link-mode

.PHONY: all check install clean FORCE
