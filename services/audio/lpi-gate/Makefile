PREFIX ?= /usr
DESTDIR ?=
CC ?= cc
CFLAGS ?= -O2 -g
CFLAGS += -std=gnu11 -Wall -Wextra -Werror
CPPFLAGS += -Iinclude
LDLIBS += -lasound

SRCS = lpi-gate.c audioreach.c config.c mixer.c
TEST_SRCS = tests/test_lpi_gate.c audioreach.c config.c

.PHONY: all check install clean

all: lpi-gate

lpi-gate: $(SRCS) audioreach.h config.h mixer.h include/sound/q6apm-lpi.h
	$(CC) $(CPPFLAGS) $(CFLAGS) $(LDFLAGS) -o $@ $(SRCS) $(LDLIBS)

tests/test_lpi_gate: $(TEST_SRCS) audioreach.h config.h include/sound/q6apm-lpi.h
	$(CC) $(CPPFLAGS) $(CFLAGS) -o $@ $(TEST_SRCS)

check: tests/test_lpi_gate
	./tests/test_lpi_gate

install: lpi-gate
	install -Dm755 lpi-gate $(DESTDIR)$(PREFIX)/bin/lpi-gate
	install -Dm644 packaging/lpi-gate.service $(DESTDIR)$(PREFIX)/lib/systemd/system/lpi-gate.service
	sed -i 's|/usr/bin/lpi-gate|$(PREFIX)/bin/lpi-gate|g' $(DESTDIR)$(PREFIX)/lib/systemd/system/lpi-gate.service
	install -Dm644 packaging/70-q6apm-lpi.rules $(DESTDIR)$(PREFIX)/lib/udev/rules.d/70-q6apm-lpi.rules
	install -Dm644 packaging/lpi-gate.sysusers $(DESTDIR)$(PREFIX)/lib/sysusers.d/lpi-gate.conf
	for f in devices/*.conf; do \
		install -Dm644 "$$f" "$(DESTDIR)$(PREFIX)/share/lpi-gate/$$(basename "$$f")"; \
	done
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/lpi-gate/LICENSE

clean:
	rm -f lpi-gate tests/test_lpi_gate
