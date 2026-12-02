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
	install -Dm755 $(BIN)/stylus-link $(DESTDIR)$(PREFIX)/bin/stylus-link
	install -Dm644 packaging/stylus-link.service $(DESTDIR)$(PREFIX)/lib/systemd/system/stylus-link.service
	sed -i 's|/usr/bin/stylus-link|$(PREFIX)/bin/stylus-link|g' $(DESTDIR)$(PREFIX)/lib/systemd/system/stylus-link.service
	install -Dm644 packaging/70-stylus-link.rules $(DESTDIR)$(PREFIX)/lib/udev/rules.d/70-stylus-link.rules
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/stylus-link/LICENSE
