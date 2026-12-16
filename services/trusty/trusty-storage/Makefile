PREFIX ?= /usr
DESTDIR ?=
CC ?= cc
CFLAGS ?= -O2 -g
CFLAGS += -std=gnu11 -Wall -Wextra -Werror -D_FORTIFY_SOURCE=2 -fstack-protector-strong
SAN = -fsanitize=address,undefined -fno-omit-frame-pointer

.PHONY: all check install clean
all: trusty-storage trusty-apploader

trusty-storage: trusty-storage.c policy.c policy.h storage-proto.h
	$(CC) $(CFLAGS) $(LDFLAGS) -o $@ trusty-storage.c policy.c

trusty-apploader: trusty-apploader.c
	$(CC) $(CFLAGS) $(LDFLAGS) -o $@ trusty-apploader.c

tests/test_policy: tests/test_policy.c policy.c policy.h storage-proto.h
	$(CC) -std=gnu11 -Wall -Wextra -Werror -g $(SAN) -o $@ tests/test_policy.c policy.c

check: tests/test_policy trusty-storage trusty-apploader
	./tests/test_policy

install: trusty-storage trusty-apploader
	install -Dm755 trusty-storage $(DESTDIR)$(PREFIX)/bin/trusty-storage
	install -Dm755 trusty-apploader $(DESTDIR)$(PREFIX)/bin/trusty-apploader
	install -Dm644 packaging/trusty-storage.service $(DESTDIR)$(PREFIX)/lib/systemd/system/trusty-storage.service
	install -Dm644 packaging/trusty-apploader.service $(DESTDIR)$(PREFIX)/lib/systemd/system/trusty-apploader.service
	install -Dm644 packaging/70-trusty.rules $(DESTDIR)$(PREFIX)/lib/udev/rules.d/70-trusty.rules
	install -Dm644 packaging/tail-units $(DESTDIR)$(PREFIX)/lib/phonewave/tail-units/trusty-storage
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/trusty-storage/LICENSE

clean:
	rm -f trusty-storage trusty-apploader tests/test_policy
