PREFIX ?= /usr
DESTDIR ?=
CARGO ?= cargo
# The Rust target of a cross build, such as aarch64-unknown-linux-gnu.
TARGET ?=
BIN = target/$(if $(TARGET),$(TARGET)/)release
# The units of packaging/folders.d that wait for the key: each gets the
# drop-in that holds it until the PIN.
WAITING_UNITS = NetworkManager.service bluetooth.service fprintd.service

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
	install -Dm644 packaging/phonewave-encryption-unlocked.path $(DESTDIR)$(PREFIX)/lib/systemd/system/phonewave-encryption-unlocked.path
	install -Dm644 packaging/phonewave-encryption-unlocked.service $(DESTDIR)$(PREFIX)/lib/systemd/system/phonewave-encryption-unlocked.service
	install -dm755 $(DESTDIR)$(PREFIX)/lib/systemd/system/phonewave-encryption.service.wants
	ln -sf ../phonewave-encryption-unlocked.path $(DESTDIR)$(PREFIX)/lib/systemd/system/phonewave-encryption.service.wants/phonewave-encryption-unlocked.path
	sed -i 's|/usr/bin/phonewave-encryption|$(PREFIX)/bin/phonewave-encryption|g' $(DESTDIR)$(PREFIX)/lib/systemd/system/phonewave-encryption.service $(DESTDIR)$(PREFIX)/lib/systemd/system/phonewave-encryption-unlocked.service
	install -Dm644 -t $(DESTDIR)$(PREFIX)/lib/phonewave-encryption/folders.d packaging/folders.d/*.conf
	for unit in $(WAITING_UNITS); do \
		install -Dm644 packaging/dropins/phonewave-encryption.conf $(DESTDIR)$(PREFIX)/lib/systemd/system/$$unit.d/phonewave-encryption.conf; \
	done
	install -Dm644 packaging/phonewave-encryption.sysusers $(DESTDIR)$(PREFIX)/lib/sysusers.d/phonewave-encryption.conf
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/phonewave-encryption/LICENSE
