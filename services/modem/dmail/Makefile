PREFIX ?= /usr
DESTDIR ?=
CARGO ?= cargo
# The Rust target of a cross build, such as aarch64-unknown-linux-gnu.
TARGET ?=
BIN = target/$(if $(TARGET),$(TARGET)/)release

.PHONY: all check install
all:
	$(CARGO) build --release --locked $(if $(TARGET),--target $(TARGET))
check:
	$(CARGO) fmt --check
	$(CARGO) clippy --locked --all-targets -- -D warnings
	$(CARGO) test --locked
install:
	install -Dm755 $(BIN)/dmail $(DESTDIR)$(PREFIX)/bin/dmail
	install -Dm755 $(BIN)/dmailctl $(DESTDIR)$(PREFIX)/bin/dmailctl
	install -Dm644 packaging/dmail.service $(DESTDIR)$(PREFIX)/lib/systemd/system/dmail.service
	install -Dm755 packaging/modem-setup $(DESTDIR)$(PREFIX)/lib/dmail/modem-setup
	sed -i 's|/usr/bin/dmail|$(PREFIX)/bin/dmail|g' $(DESTDIR)$(PREFIX)/lib/systemd/system/dmail.service
	install -Dm644 packaging/org.dmail.conf $(DESTDIR)$(PREFIX)/share/dbus-1/system.d/org.dmail.conf
	install -Dm644 packaging/geoclue.conf $(DESTDIR)/etc/geoclue/conf.d/90-dmail.conf
	ln -sf /run/dmail/geoclue-wifi.conf $(DESTDIR)/etc/geoclue/conf.d/91-dmail-wifi.conf
	install -Dm644 packaging/dmail.sysusers $(DESTDIR)$(PREFIX)/lib/sysusers.d/dmail.conf
	install -Dm644 packaging/tail-units $(DESTDIR)$(PREFIX)/lib/phonewave/tail-units/dmail
	install -Dm644 packaging/encryption-folders.conf $(DESTDIR)$(PREFIX)/lib/phonewave-encryption/folders.d/60-dmail.conf
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/dmail/LICENSE
