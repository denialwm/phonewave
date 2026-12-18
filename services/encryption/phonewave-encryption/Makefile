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
	install -Dm755 $(BIN)/phonewave-encryption $(DESTDIR)$(PREFIX)/bin/phonewave-encryption
	install -Dm644 packaging/phonewave-encryption.socket $(DESTDIR)$(PREFIX)/lib/systemd/system/phonewave-encryption.socket
	install -Dm644 packaging/phonewave-encryption.service $(DESTDIR)$(PREFIX)/lib/systemd/system/phonewave-encryption.service
	sed -i 's|/usr/bin/phonewave-encryption|$(PREFIX)/bin/phonewave-encryption|g' $(DESTDIR)$(PREFIX)/lib/systemd/system/phonewave-encryption.service
	install -Dm644 packaging/phonewave-encryption.sysusers $(DESTDIR)$(PREFIX)/lib/sysusers.d/phonewave-encryption.conf
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/phonewave-encryption/LICENSE
