#!/bin/sh
# Usage: packaging/build-msi.sh path/to/pdf-editor.exe output.msi [version]
# Needs wixl (Debian/Ubuntu: apt install wixl).
set -e
exe=$(realpath "$1"); out=$(realpath -m "$2")
cd "$(dirname "$0")/.."
version=${3:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}
wixl -a x64 -D Version="$version" -D Exe="$exe" -o "$out" packaging/installer.wxs
