PREFIX ?= /usr
DESTDIR ?=
CC ?= cc
CFLAGS ?= -O2 -g
CFLAGS += -std=gnu11 -Wall -Wextra -Werror -D_FORTIFY_SOURCE=2 -fstack-protector-strong
SAN = -fsanitize=address,undefined -fno-omit-frame-pointer

.PHONY: all check install clean
all: trusty-keymaster

trusty-keymaster: trusty-keymaster.c keymaster-proto.h
	$(CC) $(CFLAGS) $(LDFLAGS) -o $@ trusty-keymaster.c

tests/test_proto: tests/test_proto.c keymaster-proto.h
	$(CC) -std=gnu11 -Wall -Wextra -Werror -g $(SAN) -I. -o $@ tests/test_proto.c

check: tests/test_proto trusty-keymaster
	./tests/test_proto

install: trusty-keymaster
	install -Dm755 trusty-keymaster $(DESTDIR)$(PREFIX)/bin/trusty-keymaster
	install -Dm644 packaging/trusty-keymaster.service $(DESTDIR)$(PREFIX)/lib/systemd/system/trusty-keymaster.service
	install -Dm644 packaging/tail-units $(DESTDIR)$(PREFIX)/lib/phonewave/tail-units/trusty-keymaster
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/trusty-keymaster/LICENSE

clean:
	rm -f trusty-keymaster tests/test_proto
