#!/usr/bin/env bash
# Build stripped release binaries and pack them into dist/.
#
# Usage: scripts/release.sh [target ...]
# With no argument it builds for this machine (musl on Linux, so the binary is static).
# Each target needs its rust-std installed: rustup target add <target>
# Cross-compiling to macOS needs a linker for that target, so build it on a Mac
# (the GitHub workflow does that).
set -euo pipefail

cd "$(dirname "$0")/.."

name=logtui
version=$(cargo pkgid | sed 's/.*[#@]//')

if [ "$#" -eq 0 ]; then
    host=$(rustc -vV | sed -n 's/^host: //p')
    case "$host" in
        x86_64-unknown-linux-gnu) set -- x86_64-unknown-linux-musl ;;
        aarch64-unknown-linux-gnu) set -- aarch64-unknown-linux-musl ;;
        *) set -- "$host" ;;
    esac
fi

mkdir -p dist
for target in "$@"; do
    echo "==> $target"
    cargo build --release --locked --target "$target"
    dir="target/$target/release"
    pack="$name-$version-$target"
    stage=$(mktemp -d)
    mkdir "$stage/$pack"
    cp README.md LICENSE THIRD-PARTY-NOTICES.txt "$stage/$pack/"
    cp "$dir/$name" "$stage/$pack/"
    tar -C "$stage" -czf "dist/$pack.tar.gz" "$pack"
    out="dist/$pack.tar.gz"
    rm -rf "$stage"
    echo "    $out"
done

(cd dist && sha256sum "$name"-"$version"-* > SHA256SUMS)
