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
	install -Dm755 $(BIN)/phonewave-boot $(DESTDIR)$(PREFIX)/bin/phonewave-boot
	install -Dm644 packaging/phonewave-boot-accept.service $(DESTDIR)$(PREFIX)/lib/systemd/system/phonewave-boot-accept.service
	sed -i 's|/usr/bin/phonewave-boot|$(PREFIX)/bin/phonewave-boot|g' $(DESTDIR)$(PREFIX)/lib/systemd/system/phonewave-boot-accept.service
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/phonewave-boot/LICENSE
