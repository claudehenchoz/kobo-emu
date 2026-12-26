#!/bin/sh
# Install or update kobo-emu for the current user, without root:
#   curl -fsSL https://raw.githubusercontent.com/claudehenchoz/kobo-emu/main/install.sh | sh
# KOBO_EMU_VERSION=v0.1.0 picks a version, KOBO_EMU_PREFIX another place than
# ~/.local. Emulated devices live elsewhere and are kept.
set -eu
main() {
    [ "$(uname -s) $(uname -m)" = "Linux x86_64" ] || { echo "kobo-emu needs Linux on x86-64." >&2; exit 1; }
    prefix=${KOBO_EMU_PREFIX:-$HOME/.local}
    name=kobo-emu-x86_64-linux
    releases=https://github.com/claudehenchoz/kobo-emu/releases
    if [ -n "${KOBO_EMU_VERSION:-}" ]; then url=$releases/download/$KOBO_EMU_VERSION; else url=$releases/latest/download; fi
    url=${KOBO_EMU_URL:-$url}
    mkdir -p "$prefix/bin" "$prefix/lib"
    new=$(mktemp -d "$prefix/lib/.kobo-emu-XXXXXX")
    trap 'rm -rf "$new"' EXIT
    echo "Downloading $url/$name.tar.gz"
    curl -fsSL -o "$new/$name.tar.gz" "$url/$name.tar.gz"
    curl -fsSL -o "$new/$name.tar.gz.sha256" "$url/$name.tar.gz.sha256"
    (cd "$new" && sha256sum -c "$name.tar.gz.sha256" && tar xzf "$name.tar.gz")
    rm -rf "$prefix/lib/kobo-emu"
    mv "$new/$name" "$prefix/lib/kobo-emu"
    ln -sf ../lib/kobo-emu/kobo-emu "$prefix/bin/kobo-emu"
    echo "Installed $("$prefix/bin/kobo-emu" --version) as $prefix/bin/kobo-emu"
    case ":$PATH:" in *":$prefix/bin:"*) ;; *) echo "Note: $prefix/bin is not in your PATH." ;; esac
    echo "Guide for agents and scripts: $prefix/lib/kobo-emu/AGENTS.md"
    echo
    "$prefix/bin/kobo-emu" doctor || true
}
main
