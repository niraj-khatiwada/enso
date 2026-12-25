#!/bin/sh
# Package only a native Linux binary, using the same architecture names as CI.
set -eu
cd "$(dirname "$0")/.."

case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) arch=x64 ;;
    Linux-aarch64|Linux-arm64) arch=arm64 ;;
    *) echo "Run make linux on x86_64 or ARM64 Linux." >&2; exit 1 ;;
esac

cargo build --release --locked --bin enso --target-dir target
exec ./scripts/package-linux.sh "$arch" dist
