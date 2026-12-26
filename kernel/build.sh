#!/bin/sh
# Download Linux and build the guest kernel with clang/lld.
# Usage: kernel/build.sh [make targets]
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
VERSION=6.12.123
SHA256=392e4f76ff9c70efabf4dc6d35ed340934b8b8c58e1c02fe8e19c53d842d37d5
SRC=${KSRC:-$ROOT/build/src/linux-$VERSION}
OUT=$ROOT/build/kernel
mkdir -p "$OUT"
export KBUILD_BUILD_USER=kobo-emu KBUILD_BUILD_HOST=kobo-emu
if [ ! -f "$SRC/Makefile" ]; then
    mkdir -p "$ROOT/build/src"
    [ -f "$SRC.tar.xz" ] || curl -fL -o "$SRC.tar.xz" "https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-$VERSION.tar.xz"
    echo "$SHA256  $SRC.tar.xz" | sha256sum -c -
    tar xf "$SRC.tar.xz" -C "$ROOT/build/src"
fi
mk() { make -s -C "$SRC" O="$OUT" ARCH=arm LLVM=1 LLVM_IAS=1 "$@"; }
# The driver adds Kobo's /sys/power/state-extended, so it needs this symbol.
grep -q 'EXPORT_SYMBOL_GPL(power_kobj)' "$SRC/kernel/power/main.c" ||
    sed -i 's/^struct kobject \*power_kobj;$/&\nEXPORT_SYMBOL_GPL(power_kobj);/' "$SRC/kernel/power/main.c"
# The firmware expects its storage at /dev/mmcblk0. QEMU's SD card reaches only
# 3 MB/s, so a virtio disk takes the name.
sed -i 's/virtblk_name_format("vd", index, vblk->disk->disk_name, DISK_NAME_LEN);/snprintf(vblk->disk->disk_name, DISK_NAME_LEN, "mmcblk%d", index);/
        s/^static int virtblk_name_format/static int __maybe_unused virtblk_name_format/' "$SRC/drivers/block/virtio_blk.c"
if [ ! -f "$OUT/.config" ] || [ "$ROOT/kernel/kobo.config" -nt "$OUT/.config" ]; then
    mk KCONFIG_ALLCONFIG="$ROOT/kernel/kobo.config" allnoconfig
    touch "$OUT/.config"
    grep -E '^CONFIG_[A-Za-z0-9_]+=[^n]' "$ROOT/kernel/kobo.config" | while read -r l; do
        grep -qxF "$l" "$OUT/.config" || echo "not applied: $l" >&2
    done
fi
mk -j"${JOBS:-6}" "${@:-zImage}" modules
