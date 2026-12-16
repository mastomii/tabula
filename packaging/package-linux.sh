#!/usr/bin/env bash
# Builds the Linux download into dist/, for the machine's own architecture:
#   tabula-<version>-linux-<x86_64|aarch64>.tar.gz   the program, a menu entry, an icon and install.sh
# Build on the oldest distribution you want to support: the binary needs its glibc or newer.
# Usage: packaging/package-linux.sh
set -euo pipefail
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
arch=$(uname -m)
cargo build --release --locked

name="tabula-$version-linux-$arch"
stage="dist/$name"
rm -rf "$stage" "dist/$name.tar.gz"
mkdir -p "$stage"
install -m 755 target/release/tabula "$stage/tabula"
install -m 755 packaging/linux/install.sh "$stage/install.sh"
cp packaging/linux/tabula.desktop "$stage/tabula.desktop"
cp assets/icon.png "$stage/tabula.png"
cp LICENSE "$stage/LICENSE.txt"
cp assets/fonts/LICENSES.txt "$stage/FONT-LICENSES.txt"
tar -C dist -czf "dist/$name.tar.gz" "$name"
rm -rf "$stage"
ls -l dist
