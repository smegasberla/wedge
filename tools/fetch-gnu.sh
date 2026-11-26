#!/bin/sh
# Fetch the cross binutils that the golden tests use as their reference
# assembler.
#
#   ./tools/fetch-gnu.sh
#
# Downloads the AArch64 and RISC-V GNU binutils packages and extracts them under
# `tools/gnu/`, where `tests/golden.rs` and `tests/differential.rs` look for
# them. Nothing is installed system-wide and nothing is committed: `tools/gnu/`
# is ignored by git. Without it the suites skip the reference comparison and
# still run their self-contained checks.
#
# Set `WEDGE_GNU_BIN` to a directory holding `aarch64-linux-gnu-as` and friends
# to use an existing toolchain instead.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
dest="$root/tools/gnu"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM

packages="binutils-common binutils-aarch64-linux-gnu binutils-riscv64-linux-gnu"

cd "$work"
for pkg in $packages; do
    printf 'fetching %s\n' "$pkg"
    apt-get download "$pkg" >/dev/null
done

mkdir -p "$dest"
for deb in ./*.deb; do
    dpkg-deb --extract "$deb" "$dest"
done

for tool in \
    aarch64-linux-gnu-as aarch64-linux-gnu-objcopy \
    riscv64-linux-gnu-as riscv64-linux-gnu-objcopy
do
    if [ ! -x "$dest/usr/bin/$tool" ]; then
        printf 'error: %s is missing after extraction\n' "$tool" >&2
        exit 1
    fi
done

printf 'reference binutils installed under %s (ignored by git)\n' "$dest"
