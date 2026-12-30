PREFIX ?= /usr
DESTDIR ?=

.PHONY: check install
check:
	shellcheck clat tests/run.sh
	sh tests/run.sh
install:
	install -Dm755 clat $(DESTDIR)$(PREFIX)/lib/clat/clat
	install -Dm644 packaging/clat.service $(DESTDIR)$(PREFIX)/lib/systemd/system/clat.service
	sed -i 's|/usr/lib/clat/clat|$(PREFIX)/lib/clat/clat|g' $(DESTDIR)$(PREFIX)/lib/systemd/system/clat.service
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/clat/LICENSE
