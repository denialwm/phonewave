PREFIX ?= /usr
DESTDIR ?=
CC ?= cc
CFLAGS ?= -O2 -g
CFLAGS += -std=gnu11 -Wall -Wextra -Werror
LDLIBS += -lasound

.PHONY: all check install clean

all: tfadsp-calibration

tfadsp-calibration: tfadsp-calibration.c tfadsp.c tfadsp.h
	$(CC) $(CPPFLAGS) $(CFLAGS) $(LDFLAGS) -o $@ tfadsp-calibration.c tfadsp.c $(LDLIBS)

tests/test_tfadsp: tests/test_tfadsp.c tfadsp.c tfadsp.h
	$(CC) $(CPPFLAGS) $(CFLAGS) -o $@ tests/test_tfadsp.c tfadsp.c

check: tests/test_tfadsp
	./tests/test_tfadsp

install: tfadsp-calibration
	install -Dm755 tfadsp-calibration $(DESTDIR)$(PREFIX)/lib/tfadsp-calibration/tfadsp-calibration
	install -Dm644 packaging/tfadsp-calibration@.service $(DESTDIR)$(PREFIX)/lib/systemd/system/tfadsp-calibration@.service
	sed -i 's|/usr/lib/tfadsp-calibration/|$(PREFIX)/lib/tfadsp-calibration/|g' $(DESTDIR)$(PREFIX)/lib/systemd/system/tfadsp-calibration@.service
	install -Dm644 packaging/70-tfadsp-calibration.rules $(DESTDIR)$(PREFIX)/lib/udev/rules.d/70-tfadsp-calibration.rules
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/tfadsp-calibration/LICENSE

clean:
	rm -f tfadsp-calibration tests/test_tfadsp
