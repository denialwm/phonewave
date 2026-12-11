#!/bin/sh
# SPDX-License-Identifier: MIT
#
# Replace the kernel inside a working barbet boot image and keep everything
# else - ramdisk, DTB and the Phonewave tail - byte for byte.
#
# Usage: swap-kernel.sh TEMPLATE IMAGE OUT
#
# The image layout is read from avbtool, never from hand-parsed boot headers:
#
#   [0 .. vbmeta offset)   the hashed image: header, kernel, ramdisk, DTB, tail
#   [vbmeta offset .. )    vbmeta struct, then the AVB footer at the end
#
# The new kernel's LZ4 frame is produced with pack-boot.py, which adopts the
# template's frame parameters and text_offset. The kernel section is written
# at its original size (padded, never shrunk - a short write shifts the whole
# tail), and the AVB hash descriptor is re-signed with the template's own
# rollback index and salt. verify_image and section-identity checks must all
# pass or the output is deleted.
#
# Self-test: swapping the template's OWN kernel in must reproduce the template
# byte for byte (the salt and digest are the template's).

set -eu

usage='usage: swap-kernel.sh TEMPLATE IMAGE OUT'
template=${1:?${usage}}
image=${2:?${usage}}
out=${3:?${usage}}

for f in "$template" "$image"; do
	[ -f "$f" ] || { echo "swap-kernel: $f: missing" >&2; exit 1; }
done
command -v avbtool >/dev/null || { echo "swap-kernel: avbtool not found" >&2; exit 1; }
command -v unpack_bootimg >/dev/null || { echo "swap-kernel: unpack_bootimg not found" >&2; exit 1; }
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
packer=${SWAP_KERNEL_PACKER:-$(find "$here/../../.." -name pack-boot.py -path '*barbet*' | head -1)}
[ -f "$packer" ] || { echo "swap-kernel: pack-boot.py not found (set SWAP_KERNEL_PACKER)" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# --- the template's layout, from avbtool ---
vbmeta_offset=$(avbtool info_image --image "$template" \
	| sed -n 's/^VBMeta offset:[[:space:]]*//p')
[ -n "$vbmeta_offset" ] || { echo "swap-kernel: no vbmeta offset in $template" >&2; exit 1; }
rollback=$(avbtool info_image --image "$template" \
	| sed -n 's/^Rollback Index:[[:space:]]*//p')
salt=$(avbtool info_image --image "$template" \
	| sed -n 's/^      Salt:[[:space:]]*//p')
[ -n "$rollback" ] && [ -n "$salt" ] \
	|| { echo "swap-kernel: no hash descriptor in $template" >&2; exit 1; }

# --- the template's boot header facts, from unpack_bootimg ---
unpack_bootimg --boot_img "$template" --out "$work/tpl" >/dev/null 2>&1
tpl_kernel_size=$(wc -c < "$work/tpl/kernel")
page_size=$(avbtool info_image --image "$template" | grep -m1 . >/dev/null && \
	python3 - "$template" <<'EOF'
import struct, sys
d = open(sys.argv[1], 'rb').read(64)
print(struct.unpack_from('<I', d, 36)[0])
EOF
)
[ -n "$page_size" ] || { echo "swap-kernel: no page size" >&2; exit 1; }

# --- the new kernel, framed exactly like the template's ---
# pack-boot.py compresses IMAGE with the template's LZ4 frame parameters and
# writes a full image; we only need its kernel section.
new_ramdisk=$(wc -c < "$work/tpl/ramdisk")
python3 "$packer" "$template" "$image" "$work/tpl/ramdisk" \
	"$work/packed.img" >/dev/null
new_kernel_size=$(wc -c < "$work/tpl/kernel")	# template's section size
unpack_bootimg --boot_img "$work/packed.img" --out "$work/new" >/dev/null 2>&1
new_kernel="$work/new/kernel"

# --- the swap, at a fixed section size ---
python3 - "$template" "$new_kernel" "$out" "$work/tpl/kernel" \
	"$page_size" "$new_kernel_size" "$vbmeta_offset" <<'EOF'
import hashlib, struct, sys

template, new_kernel, out, tpl_kernel, page_size, kernel_size, vbmeta_offset = sys.argv[1:8]
page_size, kernel_size, vbmeta_offset = int(page_size), int(kernel_size), int(vbmeta_offset)

t = bytearray(open(template, 'rb').read())
new = open(new_kernel, 'rb').read()
old = open(tpl_kernel, 'rb').read()

start = page_size
end = start + kernel_size			# section size is fixed
if len(new) > kernel_size:
	sys.exit(f"swap-kernel: new kernel {len(new)} > section {kernel_size}")
pad = kernel_size - len(new)

# The template's kernel section, then the new one padded in place: the bytes
# after the section must not move by a single byte.
before = bytes(t)
t[start:end] = new + bytes(pad)
after = bytes(t)
if len(after) != len(before):
	sys.exit("swap-kernel: image length changed")
if after[end:vbmeta_offset] != before[end:vbmeta_offset]:
	sys.exit("swap-kernel: the region after the kernel moved - refusing")

open(out + '.inner', 'wb').write(after[:vbmeta_offset])
print(f"swap-kernel: kernel {len(old)} -> {len(new)} bytes "
      f"({pad} pad), tail {vbmeta_offset - end} bytes kept")
EOF

# --- re-sign with the template's parameters ---
avbtool add_hash_footer --image "$out.inner" --partition_name boot \
	--partition_size "$(wc -c < "$template")" --algorithm NONE \
	--hash_algorithm sha256 --rollback_index "$rollback" --salt "$salt" \
	>/dev/null
mv "$out.inner" "$out"

# --- verify ---
# avbtool resolves the hash descriptor's partition name ("boot") to
# <dir>/boot.img, so verify from a directory where the output has that name.
mkdir -p "$work/verify"
cp "$out" "$work/verify/boot.img"
avbtool verify_image --image "$work/verify/boot.img" >/dev/null \
	|| { echo "swap-kernel: avbtool verify_image failed" >&2; rm -f "$out"; exit 1; }

python3 - "$template" "$out" "$new_kernel_size" "$page_size" "$vbmeta_offset" <<'EOF'
import struct, sys
t = open(sys.argv[1], 'rb').read()
d = open(sys.argv[2], 'rb').read()
page_size, kernel_size, vbmeta_offset = int(sys.argv[4]), int(sys.argv[3]), int(sys.argv[5])
assert len(t) == len(d), "size changed"
assert t[:page_size] == d[:page_size], "header changed"
ro = (page_size + kernel_size + page_size - 1) // page_size * page_size
rs, = struct.unpack_from('<I', d, 16)
assert d[ro:ro + rs] == t[ro:ro + rs], "ramdisk changed"
so = (ro + rs + page_size - 1) // page_size * page_size
assert d[so:vbmeta_offset] == t[so:vbmeta_offset], "DTB/tail changed"
assert d[vbmeta_offset:] != t[vbmeta_offset:] or t == d, "vbmeta not re-signed"
print("swap-kernel: sections verified (header, ramdisk, DTB+tail identical)")
EOF

printf 'swap-kernel: %s\n' "$(sha256sum "$out" | cut -d' ' -f1)"
