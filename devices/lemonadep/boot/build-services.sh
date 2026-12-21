#!/usr/bin/env bash
# Build the camera and sensor services against the target release.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
src=$(realpath "$here/../../../services")
target=aarch64-unknown-linux-gnu
root=$(realpath "${1:?usage: build-services.sh RELEASE_ROOT OUT}")
out=$(realpath -m "${2:?missing output directory}")
test -f "$root/usr/lib/Scrt1.o"
mkdir "$out"
export DENIAL_SYSROOT="$root"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="$here/cc-arm"
export CARGO_INCREMENTAL=0
export LC_ALL=C
# The release supplies the target C runtime. Keep paths from the local
# Cargo registry out of the binaries, including panic messages.
registry=$(realpath "${CARGO_HOME:-$HOME/.cargo}")
flags=${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS:-}
flags+=" --remap-path-prefix=$registry=cargo --remap-path-prefix=$src=services"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="$flags"
build_service() {
    local project=$1
    shift
    cargo build --release --frozen --manifest-path "$src/$project/Cargo.toml" \
        --target "$target" --target-dir "$out/target" -j "${JOBS:-4}" "$@"
}
build_service camera/braun --bin braun --bin braunctl
build_service sensors/steinerd --bin steinerd --bin steinerctl
for tool in braun braunctl steinerd steinerctl; do
    install -m755 "$out/target/$target/release/$tool" "$out/$tool"
    readelf -h "$out/$tool" | grep -E 'Machine: +AArch64$'
    readelf -d "$out/$tool" | grep NEEDED
done
