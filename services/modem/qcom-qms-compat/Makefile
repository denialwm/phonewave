CROSS_COMPILE ?= aarch64-linux-gnu-
HOSTCC ?= cc
FLAGS = -Wall -Wextra -Werror -Os
DESTDIR ?=
PREFIX = $(DESTDIR)/usr/lib/qcom-qms-compat
.PHONY: all install test
all: build/supervisor build/root/qprop
build:
	mkdir -p $@
build/root/qms/qms: | build
	test -n "$(IMAGES)"
	python3 -B tools/extract.py "$(IMAGES)" build/root
build/root/qprop: src/qms_prop.c build/root/qms/qms
	umask 022 && $(CROSS_COMPILE)gcc $(FLAGS) -nostdlib -fPIE -pie -Wl,--hash-style=both,-z,now,-z,relro,--allow-shlib-undefined,--dynamic-linker=/system/bin/linker64 -o $@ $< -Lbuild/root/qms -lc
build/supervisor: src/supervisor.c src/*.h | build
	umask 022 && $(CROSS_COMPILE)gcc $(FLAGS) -static -s -o $@ $<
test: all
	$(HOSTCC) $(FLAGS) -Isrc tests/test_registry.c -o build/test_registry
	build/test_registry
	cd build/root/qms && sha256sum --quiet -c ../../../tools/sony.sha256
	cd build/root/vendor/etc/seccomp_policy && sha256sum --quiet -c ../../../../../tools/policy.sha256
	python3 -B tools/elfcheck.py build/root/qms
	python3 -B tests/test_bundle.py
	python3 -B tests/test_probe.py
install: test
	install -Dm755 build/supervisor "$(PREFIX)/supervisor"
	cp -R build/root "$(PREFIX)/"
	install -Dm644 systemd/qcom-qms-compat.service "$(DESTDIR)/usr/lib/systemd/system/qcom-qms-compat.service"

.PHONY: tail
tail: test
	test -n "$(OVERLAY)"
	python3 -B tools/tail.py "$(OVERLAY)"
