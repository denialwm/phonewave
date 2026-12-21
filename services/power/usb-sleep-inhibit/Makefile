PREFIX ?= /usr
DESTDIR ?=
CC ?= cc
PKG_CONFIG ?= pkg-config
CFLAGS ?= -O2 -g
override CFLAGS += -std=gnu11 -Wall -Wextra -Werror
SYSTEMD_CFLAGS := $(shell $(PKG_CONFIG) --cflags libsystemd)
SYSTEMD_LIBS := $(shell $(PKG_CONFIG) --libs libsystemd)

.PHONY: all check install clean
all: usb-sleep-inhibit

usb-sleep-inhibit: main.c usb_state.c usb_state.h
	$(CC) $(CFLAGS) $(SYSTEMD_CFLAGS) $(LDFLAGS) -o $@ main.c usb_state.c $(SYSTEMD_LIBS)

tests/test_usb_sleep_inhibit: tests/test_usb_sleep_inhibit.c usb_state.c usb_state.h
	$(CC) $(CFLAGS) -I. $(LDFLAGS) -o $@ tests/test_usb_sleep_inhibit.c usb_state.c

check: usb-sleep-inhibit tests/test_usb_sleep_inhibit
	./tests/test_usb_sleep_inhibit
	if command -v shellcheck >/dev/null 2>&1; then shellcheck tests/run.sh; fi
	sh tests/run.sh

install: usb-sleep-inhibit
	install -Dm755 usb-sleep-inhibit $(DESTDIR)$(PREFIX)/bin/usb-sleep-inhibit
	install -Dm644 packaging/usb-sleep-inhibit.service $(DESTDIR)$(PREFIX)/lib/systemd/system/usb-sleep-inhibit.service
	sed -i 's|/usr/bin/usb-sleep-inhibit|$(PREFIX)/bin/usb-sleep-inhibit|g' $(DESTDIR)$(PREFIX)/lib/systemd/system/usb-sleep-inhibit.service
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/usb-sleep-inhibit/LICENSE

clean:
	rm -f usb-sleep-inhibit tests/test_usb_sleep_inhibit
