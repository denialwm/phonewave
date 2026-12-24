PREFIX ?= /usr
DESTDIR ?=
CARGO ?= cargo
# Where the tones are written before they are installed.
TONES ?= target/tones
KINDS = ringtones notifications alarms

.PHONY: all check install
# The synthesizer runs here, whatever phone the tones are for.
all:
	$(CARGO) run --release --locked -- $(TONES)
check:
	$(CARGO) fmt --check
	$(CARGO) clippy --locked --all-targets -- -D warnings
	$(CARGO) test --release --locked
install:
	for kind in $(KINDS); do \
	  install -d $(DESTDIR)$(PREFIX)/share/sounds/denial/$$kind && \
	  install -m644 -t $(DESTDIR)$(PREFIX)/share/sounds/denial/$$kind $(TONES)/$$kind/*.wav || exit 1; \
	done
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/denial-sounds/LICENSE
