#!/bin/sh
# Optional: build a faster qemu-system-arm for this computer. The emulator
# uses build/qemu/qemu-system-arm if it exists, otherwise the system's QEMU.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
VERSION=11.2.0
SHA512=81fba40ce491f8f1078a76214936af2e3973cc124264800a26e0dd0b6fb2321e8127fea3e1176dd7b3fdedb109deb06c315e696f711f9496bf9bd9135b574fd1
SRC=$ROOT/build/src/qemu-$VERSION
OUT=$ROOT/build/qemu
if [ ! -f "$SRC/.kobo-emu" ]; then
    mkdir -p "$ROOT/build/src"
    [ -f "$SRC.tar.xz" ] || curl -fL -o "$SRC.tar.xz" "https://download.qemu.org/qemu-$VERSION.tar.xz"
    echo "$SHA512  $SRC.tar.xz" | sha512sum -c -
    rm -rf "$SRC"
    tar xf "$SRC.tar.xz" -C "$ROOT/build/src"
    for p in "$ROOT"/qemu/*.patch; do patch -d "$SRC" -p1 < "$p"; done
    touch "$SRC/.kobo-emu"
fi
mkdir -p "$OUT"
cd "$OUT"
[ -f build.ninja ] || "$SRC/configure" --target-list=arm-softmmu --without-default-features \
    --enable-tcg --enable-slirp --enable-lto --disable-werror --disable-docs \
    --extra-cflags="-march=native"
ninja -j"${JOBS:-6}" qemu-system-arm
