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
	install -Dm755 $(BIN)/phonewave-pushd $(DESTDIR)$(PREFIX)/bin/phonewave-pushd
	install -Dm644 packaging/phonewave-pushd.service $(DESTDIR)$(PREFIX)/lib/systemd/user/phonewave-pushd.service
	install -Dm644 packaging/org.unifiedpush.Distributor.phonewave.service $(DESTDIR)$(PREFIX)/share/dbus-1/services/org.unifiedpush.Distributor.phonewave.service
	install -Dm644 packaging/org.denialwm.Push.service $(DESTDIR)$(PREFIX)/share/dbus-1/services/org.denialwm.Push.service
	sed -i 's|/usr/bin/phonewave-pushd|$(PREFIX)/bin/phonewave-pushd|g' \
		$(DESTDIR)$(PREFIX)/lib/systemd/user/phonewave-pushd.service \
		$(DESTDIR)$(PREFIX)/share/dbus-1/services/org.unifiedpush.Distributor.phonewave.service \
		$(DESTDIR)$(PREFIX)/share/dbus-1/services/org.denialwm.Push.service
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/phonewave-pushd/LICENSE
