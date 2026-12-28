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
	$(CARGO) test --release --locked
install:
	install -Dm755 $(BIN)/denial-sounds $(DESTDIR)$(PREFIX)/bin/denial-sounds
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/denial-sounds/LICENSE
