SYSROOT ?= /mnt/development/denial-os/cross/alarm-sysroot
QAIRT_ROOT ?= $(HOME)/.cache/denial-gaming/qairt/qairt/2.44.0.260225
CROSS_CC ?= clang --target=aarch64-unknown-linux-gnu --sysroot=$(SYSROOT) -fuse-ld=lld
CFLAGS ?= -O2 -Wall -Wextra -std=gnu11 -pthread -I$(QAIRT_ROOT)/include/QNN
LDFLAGS ?= -ldl -lm -lpthread -Wl,--enable-new-dtags

all: npud npud-test

npud: npud.c fsr4-graph.c fsr4-graph.h fg-graph.c fg-graph.h npud-proto.h
	$(CROSS_CC) $(CFLAGS) -o $@ npud.c fsr4-graph.c fg-graph.c $(LDFLAGS)

npud-test: npud-test.c npud-proto.h
	$(CROSS_CC) $(CFLAGS) -o $@ npud-test.c $(LDFLAGS)

install: npud
	install -Dm755 npud "$(DESTDIR)/usr/bin/npud"
	install -Dm644 npud.service "$(DESTDIR)/usr/lib/systemd/system/npud.service"

clean:
	rm -f npud npud-test

.PHONY: all install clean
