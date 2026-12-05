CC ?= gcc
CFLAGS ?= -O2 -Wall -Wextra -Werror
PREFIX ?= /usr

all: mtk-ccci-fsd

mtk-ccci-fsd: mtk-ccci-fsd.c
	$(CC) $(CFLAGS) $(LDFLAGS) -o $@ $<

install: mtk-ccci-fsd
	install -Dm755 mtk-ccci-fsd $(DESTDIR)$(PREFIX)/bin/mtk-ccci-fsd
	install -Dm644 mtk-ccci-fsd.service $(DESTDIR)$(PREFIX)/lib/systemd/system/mtk-ccci-fsd.service
	install -Dm644 90-mtk-ccci-fsd.rules $(DESTDIR)$(PREFIX)/lib/udev/rules.d/90-mtk-ccci-fsd.rules

clean:
	rm -f mtk-ccci-fsd

.PHONY: all install clean
