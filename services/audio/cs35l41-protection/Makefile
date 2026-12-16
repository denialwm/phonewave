PREFIX ?= /usr
DESTDIR ?=

.PHONY: check install
check:
	shellcheck cs35l41-protection tests/run.sh
	bash tests/run.sh
install:
	install -Dm755 cs35l41-protection $(DESTDIR)$(PREFIX)/lib/cs35l41-protection/cs35l41-protection
	install -Dm644 packaging/cs35l41-protection@.service $(DESTDIR)$(PREFIX)/lib/systemd/system/cs35l41-protection@.service
	sed -i 's|/usr/lib/cs35l41-protection/|$(PREFIX)/lib/cs35l41-protection/|g' $(DESTDIR)$(PREFIX)/lib/systemd/system/cs35l41-protection@.service
	install -Dm644 packaging/70-cs35l41-protection.rules $(DESTDIR)$(PREFIX)/lib/udev/rules.d/70-cs35l41-protection.rules
	install -Dm644 LICENSE $(DESTDIR)$(PREFIX)/share/licenses/cs35l41-protection/LICENSE
