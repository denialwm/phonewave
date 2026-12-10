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
	install -Dm755 $(BIN)/weatherd $(DESTDIR)$(PREFIX)/bin/weatherd
	install -Dm644 packaging/weatherd.service $(DESTDIR)$(PREFIX)/lib/systemd/user/weatherd.service
	install -Dm644 packaging/org.denialwm.Weather.service $(DESTDIR)$(PREFIX)/share/dbus-1/services/org.denialwm.Weather.service
	sed -i 's|/usr/bin/weatherd|$(PREFIX)/bin/weatherd|g' $(DESTDIR)$(PREFIX)/lib/systemd/user/weatherd.service $(DESTDIR)$(PREFIX)/share/dbus-1/services/org.denialwm.Weather.service
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/weatherd/LICENSE
