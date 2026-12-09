SYSROOT ?= /mnt/development/denial-os/cross/alarm-sysroot
QAIRT_ROOT ?= $(HOME)/.cache/denial-gaming/qairt/qairt/2.44.0.260225
CROSS_CC ?= clang --target=aarch64-unknown-linux-gnu --sysroot=$(SYSROOT) -fuse-ld=lld
CFLAGS ?= -O2 -Wall -Wextra -std=gnu11 -pthread -I$(QAIRT_ROOT)/include/QNN
LDFLAGS ?= -ldl -lm -lpthread -Wl,--enable-new-dtags

all: fsr4-npud fsr4-npud-test

fsr4-npud: fsr4-npud.c fsr4-graph.c fsr4-graph.h fsr4-npu-proto.h
	$(CROSS_CC) $(CFLAGS) -o $@ fsr4-npud.c fsr4-graph.c $(LDFLAGS)

fsr4-npud-test: fsr4-npud-test.c fsr4-npu-proto.h
	$(CROSS_CC) $(CFLAGS) -o $@ fsr4-npud-test.c $(LDFLAGS)

clean:
	rm -f fsr4-npud fsr4-npud-test

.PHONY: all clean
