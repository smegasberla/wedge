#!/bin/sh
# wedge installer for Linux and macOS.
#
# Builds a release binary from this checkout and installs it as "wedge".
# Requires a Rust toolchain (https://rustup.rs) and nothing else.
#
#   ./install.sh                  # ~/.local/bin/wedge
#   ./install.sh --prefix DIR     # DIR/bin/wedge
#   ./install.sh --system         # /usr/local/bin/wedge (may need sudo)
set -eu

BIN=wedge
SYSTEM_PREFIX=/usr/local

prefix=""
use_system=0

usage() {
    cat <<'EOF'
Usage: ./install.sh [OPTIONS]

Options:
  --prefix DIR   Install into DIR/bin (default: $HOME/.local/bin)
  --system       Install into /usr/local/bin
  -h, --help     Show this help

Environment:
  PREFIX         Same as --prefix when no flag is given

After installing, make sure the install directory is on your PATH.
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --prefix)
            [ $# -ge 2 ] || { echo "wedge: --prefix needs a directory" >&2; exit 2; }
            prefix=$2
            shift 2
            ;;
        --prefix=*)
            prefix=${1#--prefix=}
            shift
            ;;
        --system)
            use_system=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "wedge: unknown option '$1'" >&2
            echo "Try ./install.sh --help" >&2
            exit 2
            ;;
    esac
done

if [ "$use_system" -eq 1 ] && [ -z "$prefix" ]; then
    prefix=$SYSTEM_PREFIX
fi
if [ -z "$prefix" ]; then
    prefix=${PREFIX:-$HOME/.local}
fi

bin_dir=$prefix/bin

# Resolve the checkout root, following symlinks to this script.
script=$0
while [ -L "$script" ]; do
    dir=$(cd -P "$(dirname "$script")" && pwd)
    script=$(readlink "$script")
    case "$script" in
        /*) ;;
        *) script=$dir/$script ;;
    esac
done
root=$(cd -P "$(dirname "$script")" && pwd)

if [ ! -f "$root/Cargo.toml" ]; then
    echo "wedge: $root does not look like a wedge checkout (no Cargo.toml)" >&2
    exit 1
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "wedge: cargo was not found on PATH." >&2
    echo "Install a Rust toolchain first: https://rustup.rs" >&2
    exit 1
fi

echo "==> Building $BIN (release)"
(cd "$root" && cargo build --release --locked --quiet)

built=$root/target/release/$BIN
if [ ! -f "$built" ]; then
    echo "wedge: build finished but $built is missing" >&2
    exit 1
fi

echo "==> Installing to $bin_dir/$BIN"
if ! mkdir -p "$bin_dir" 2>/dev/null || ! cp "$built" "$bin_dir/$BIN" 2>/dev/null; then
    echo "wedge: cannot write to $bin_dir" >&2
    if [ "$use_system" -eq 1 ]; then
        echo "Try: sudo ./install.sh --system" >&2
    else
        echo "Pick a writable directory with: ./install.sh --prefix DIR" >&2
    fi
    exit 1
fi
chmod 755 "$bin_dir/$BIN"

"$bin_dir/$BIN" --version

case ":$PATH:" in
    *":$bin_dir:"*)
        ;;
    *)
        echo
        echo "note: $bin_dir is not on your PATH. Add it to your shell profile:"
        echo "  export PATH=\"$bin_dir:\$PATH\""
        ;;
esac

echo "==> Done. Run '$BIN --help' to get started."
