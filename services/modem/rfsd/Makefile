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
	install -Dm755 $(BIN)/rfsd $(DESTDIR)$(PREFIX)/bin/rfsd
	install -Dm644 packaging/rfsd@.service $(DESTDIR)$(PREFIX)/lib/systemd/system/rfsd@.service
	sed -i 's|/usr/bin/rfsd|$(PREFIX)/bin/rfsd|g' $(DESTDIR)$(PREFIX)/lib/systemd/system/rfsd@.service
	install -Dm644 packaging/70-rfsd.rules $(DESTDIR)$(PREFIX)/lib/udev/rules.d/70-rfsd.rules
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/rfsd/LICENSE
