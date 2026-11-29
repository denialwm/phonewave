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
	install -Dm755 $(BIN)/charge-bypassd $(DESTDIR)$(PREFIX)/bin/charge-bypassd
	install -Dm755 $(BIN)/bypassctl $(DESTDIR)$(PREFIX)/bin/bypassctl
	install -Dm755 $(BIN)/charge-bypass-windows $(DESTDIR)$(PREFIX)/bin/charge-bypass-windows
	install -Dm644 packaging/charge-bypassd.service $(DESTDIR)$(PREFIX)/lib/systemd/system/charge-bypassd.service
	sed -i 's|/usr/bin/charge-bypassd|$(PREFIX)/bin/charge-bypassd|g' $(DESTDIR)$(PREFIX)/lib/systemd/system/charge-bypassd.service
	install -Dm644 packaging/charge-bypass-windows.service $(DESTDIR)$(PREFIX)/lib/systemd/user/charge-bypass-windows.service
	sed -i 's|/usr/bin/charge-bypass-windows|$(PREFIX)/bin/charge-bypass-windows|g' $(DESTDIR)$(PREFIX)/lib/systemd/user/charge-bypass-windows.service
	install -Dm644 packaging/org.chargebypass.conf $(DESTDIR)$(PREFIX)/share/dbus-1/system.d/org.chargebypass.conf
	install -Dm644 packaging/org.chargebypass.policy $(DESTDIR)$(PREFIX)/share/polkit-1/actions/org.chargebypass.policy
	install -Dm644 packaging/49-charge-bypass.rules $(DESTDIR)$(PREFIX)/share/polkit-1/rules.d/49-charge-bypass.rules
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/charge-bypass/LICENSE
