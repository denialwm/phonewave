PREFIX ?= /usr
DESTDIR ?=
CLANG ?= clang
BPFTOOL ?= bpftool
# The loader is cross-built for the phones against their sysroot (libbpf,
# libelf, zlib), image/cross.sh's.
SYSROOT ?= /mnt/development/denial-os/cross/alarm-sysroot
TARGET ?= aarch64-linux-gnu
B = build

.PHONY: all clean install
all: $(B)/aleph2

# The kernel's types, from a perpetua v7.3 kernel with sched_ext. The program
# is CO-RE: libbpf moves every field it reads to the running kernel's layout.
$(B)/vmlinux.h: include/vmlinux/arm64/vmlinux.h.xz
	mkdir -p $(B)
	xz -dc $< > $@

$(B)/aleph2.bpf.o: src/aleph2.bpf.c src/aleph2.h $(B)/vmlinux.h
	$(CLANG) -g -O2 -ffile-prefix-map=$(CURDIR)=. -mcpu=v3 -target bpf -D__TARGET_ARCH_arm64 -mlittle-endian \
	  -I$(B) -Iinclude -Iinclude/bpf-compat -I$(SYSROOT)/usr/include \
	  -Wall -Wno-compare-distinct-pointer-types -Wno-microsoft-anon-tag -fms-extensions \
	  -c $< -o $@

$(B)/aleph2.bpf.skel.h: $(B)/aleph2.bpf.o
	$(BPFTOOL) gen object $(B)/aleph2.linked.o $<
	$(BPFTOOL) gen skeleton $(B)/aleph2.linked.o name aleph2 > $@

$(B)/aleph2: src/aleph2.c src/aleph2.h $(B)/aleph2.bpf.skel.h
	$(CLANG) --target=$(TARGET) --sysroot=$(SYSROOT) -fuse-ld=lld -O2 -g -ffile-prefix-map=$(CURDIR)=. -Wall \
	  -I$(B) -Iinclude -Isrc -o $@ src/aleph2.c -lbpf -lelf -lz -lpthread -lm

clean:
	rm -rf $(B)

install:
	install -Dm755 $(B)/aleph2 $(DESTDIR)$(PREFIX)/bin/aleph2
	install -Dm644 packaging/aleph2.service $(DESTDIR)$(PREFIX)/lib/systemd/system/aleph2.service
	sed -i 's|/usr/bin/aleph2|$(PREFIX)/bin/aleph2|g' $(DESTDIR)$(PREFIX)/lib/systemd/system/aleph2.service
