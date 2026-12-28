PREFIX ?= /usr
DESTDIR ?=
CARGO ?= cargo
# The Rust target of a cross build, such as aarch64-unknown-linux-gnu.
TARGET ?=
# The face unlock helper's compiler. Not CC: make would hand that to Cargo,
# whose build scripts are built for this machine and not for TARGET.
HELPER_CC ?= $(if $(TARGET),$(TARGET)-gcc,cc)
CFLAGS ?= -O2 -Wall -Wextra -Werror
BIN = target/$(if $(TARGET),$(TARGET)/)release

# Cargo decides what is out of date, so its step always runs.
.PHONY: all install clean $(BIN)/a16-ctl
all: $(BIN)/a16-ctl $(BIN)/a16-face-pam-helper

$(BIN)/a16-ctl:
	$(CARGO) build --release --locked $(if $(TARGET),--target $(TARGET))

$(BIN)/a16-face-pam-helper: src/a16-face-pam-helper.c | $(BIN)/a16-ctl
	$(HELPER_CC) $(CFLAGS) -o $@ $<

install:
	install -Dm755 $(BIN)/a16-ctl $(DESTDIR)$(PREFIX)/bin/a16-ctl
	install -Dm4755 $(BIN)/a16-face-pam-helper $(DESTDIR)$(PREFIX)/lib/a16/a16-face-pam-helper
	install -Dm644 systemd/a16-hotkeys.service $(DESTDIR)$(PREFIX)/lib/systemd/system/a16-hotkeys.service
	install -Dm644 systemd/a16-ltm.service $(DESTDIR)$(PREFIX)/lib/systemd/system/a16-ltm.service
	install -Dm644 udev/99-a16-charge-limit.rules $(DESTDIR)$(PREFIX)/lib/udev/rules.d/99-a16-charge-limit.rules
	install -Dm644 udev/99-a16-power-profile.rules $(DESTDIR)$(PREFIX)/lib/udev/rules.d/99-a16-power-profile.rules
	install -Dm644 tail-units $(DESTDIR)$(PREFIX)/lib/phonewave/tail-units/a16-ctl

clean:
	rm -f $(BIN)/a16-face-pam-helper
	$(CARGO) clean
