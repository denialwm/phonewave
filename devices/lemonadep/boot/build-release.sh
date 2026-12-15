#!/usr/bin/env bash
# Keep the standard linux-perpetua release layout. An incremental build can
# reuse LEMONADEP_OBJ and the output of a previous devices/config run.
set -euo pipefail
n=${1:?usage: build-release.sh N}
[[ $n =~ ^[1-9][0-9]*$ ]] || exit 2
kernel=$(realpath "${PHONEWAVE_KERNEL:?set PHONEWAVE_KERNEL}")
build=$(realpath -m "${PERPETUA_BUILD:?set PERPETUA_BUILD}")
dest=$build/releases/devices-$n-lemonadep
[[ ! -e "$dest" ]] || { echo "Release already exists: $dest" >&2; exit 1; }
obj=$(realpath -m "${LEMONADEP_OBJ:-$build/obj-lemonadep}")
base=${PERPETUA_BASE:-$(git -C "$kernel" merge-base HEAD origin/perpetua/v7.3)}
export ARCH=arm64 LLVM=1 LOCALVERSION=-devices$n-lemonadep
mkdir -p "$build/releases" "$obj"
stage=$(mktemp -d "$build/releases/.lemonadep-$n-XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
mkdir -p "$stage/artifacts" "$stage/modules-root"
cd "$kernel"
devices/config lemonadep "$obj"
args=(O="$obj" -j"${JOBS:-$(nproc)}")
if [[ -n ${CC:-} ]]; then args+=(CC="$CC"); fi
make "${args[@]}" Image modules dtbs
devices/check lemonadep "$obj" "$base"
make "${args[@]}" INSTALL_MOD_PATH="$stage/modules-root" INSTALL_MOD_STRIP=1 modules_install
version=$(cat "$obj/include/config/kernel.release")
[[ $version == *"$LOCALVERSION" ]] || { echo "Unexpected kernel release: $version" >&2; exit 1; }
test -s "$stage/modules-root/lib/modules/$version/modules.dep.bin"
cp "$obj/arch/arm64/boot/Image" "$obj/System.map" "$obj/Module.symvers" "$stage/artifacts/"
cp "$obj/arch/arm64/boot/dts/qcom/sm8350-oneplus-lemonadep.dtb" "$stage/artifacts/lemonadep.dtb"
cp "$obj/.config" "$stage/artifacts/kernel.config"
(
  cd "$stage/modules-root"
  find lib/modules -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum
) > "$stage/artifacts/modules.sha256"
python3 - "$stage" "$version" "$(git rev-parse HEAD)" <<'PY'
import hashlib
import json
from pathlib import Path
import sys

stage, version, source = sys.argv[1:]
root = Path(stage)
artifacts = {}
for path in sorted((root / 'artifacts').iterdir()):
    with path.open('rb') as f:
        artifacts[path.name] = hashlib.file_digest(f, 'sha256').hexdigest()
manifest = dict(device='lemonadep', release=version, source=source, sha256=artifacts)
(root / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
PY
mv -T "$stage" "$dest"
trap - EXIT
echo "$dest"
