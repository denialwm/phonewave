PREFIX ?= /usr
DESTDIR ?=
CARGO ?= cargo
# The Rust target of a cross build, such as aarch64-unknown-linux-gnu.
TARGET ?=
CC ?= $(if $(TARGET),$(TARGET)-gcc,cc)
CFLAGS ?= -O2 -Wall -Wextra -Werror
BIN = target/$(if $(TARGET),$(TARGET)/)release

.PHONY: all install clean
all: $(BIN)/a16-ctl $(BIN)/a16-face-pam-helper

$(BIN)/a16-ctl:
	$(CARGO) build --release --locked $(if $(TARGET),--target $(TARGET))

$(BIN)/a16-face-pam-helper: src/a16-face-pam-helper.c | $(BIN)/a16-ctl
	$(CC) $(CFLAGS) -o $@ $<

install: all
	install -Dm755 $(BIN)/a16-ctl $(DESTDIR)$(PREFIX)/bin/a16-ctl
	install -Dm4755 $(BIN)/a16-face-pam-helper $(DESTDIR)$(PREFIX)/lib/a16/a16-face-pam-helper

clean:
	rm -f $(BIN)/a16-face-pam-helper
	$(CARGO) clean
