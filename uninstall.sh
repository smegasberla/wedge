#!/bin/sh
# wedge uninstaller for Linux and macOS.
#
# Removes the installed "wedge" binary from the same location install.sh uses.
#
#   ./uninstall.sh                # ~/.local/bin/wedge
#   ./uninstall.sh --prefix DIR   # DIR/bin/wedge
#   ./uninstall.sh --system       # /usr/local/bin/wedge (may need sudo)
set -eu

BIN=wedge
SYSTEM_PREFIX=/usr/local

prefix=""
use_system=0

usage() {
    cat <<'EOF'
Usage: ./uninstall.sh [OPTIONS]

Options:
  --prefix DIR   Remove DIR/bin/wedge (default: $HOME/.local/bin)
  --system       Remove /usr/local/bin/wedge
  -h, --help     Show this help

Environment:
  PREFIX         Same as --prefix when no flag is given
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
            echo "Try ./uninstall.sh --help" >&2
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

target=$prefix/bin/$BIN

if [ ! -e "$target" ] && [ ! -L "$target" ]; then
    echo "wedge: nothing to do, $target is not installed"
    exit 0
fi

if ! rm -f "$target"; then
    echo "wedge: cannot remove $target" >&2
    if [ "$use_system" -eq 1 ]; then
        echo "Try: sudo ./uninstall.sh --system" >&2
    fi
    exit 1
fi

echo "==> Removed $target"
echo "The build directory target/ was left alone; delete it or the checkout if you are done."
