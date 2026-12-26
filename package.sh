#!/bin/sh
# Pack a release from what kernel/build.sh, guest/build.sh and
# `cargo build --release` made. The result is in build/release.
set -eu
cd "$(dirname "$0")"
NAME=kobo-emu-x86_64-linux
OUT=build/release
DIR=$OUT/$NAME
rm -rf "$DIR"
mkdir -p "$DIR/guest/stubs"
cp "${BINARY:-host/target/release/kobo-emu}" README.md AGENTS.md LICENSE "$DIR/"
chmod 755 "$DIR/kobo-emu"
cp -R devices "$DIR/"
cp build/guest/zImage build/guest/initramfs.gz build/guest/kobo-guest "$DIR/guest/"
cp build/guest/stubs/*.ko "$DIR/guest/stubs/"
python3 tests/licenses.py > "$DIR/THIRD-PARTY.txt"
# Only our own files, listed here one by one; nothing of Kobo's may slip in.
(cd "$DIR" && find . -type f | grep -vxE '\./(kobo-emu|README\.md|AGENTS\.md|LICENSE|THIRD-PARTY\.txt|devices/[a-z0-9-]+\.toml|guest/(zImage|initramfs\.gz|kobo-guest|stubs/[a-z0-9_]+\.ko))') &&
    { echo "unexpected files in the package" >&2; exit 1; }
tar czf "$OUT/$NAME.tar.gz" --owner=0 --group=0 --sort=name -C "$OUT" "$NAME"
(cd "$OUT" && sha256sum "$NAME.tar.gz" > "$NAME.tar.gz.sha256" && ls -l && cat "$NAME.tar.gz.sha256")
