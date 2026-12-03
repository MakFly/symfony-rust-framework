#!/usr/bin/env bash
# Caps the size of this checkout's Cargo target directory.
# Usage: scripts/cargo-gc.sh [limit in GiB, default 8]
# Run it from the checkout root while no build or test is running.
set -euo pipefail
limit_gib="${1:-8}"
target="${CARGO_TARGET_DIR:-target}"
if [ ! -d "$target" ]; then
    echo "cargo-gc: no $target directory"
    exit 0
fi
size_kib=$(du -sk "$target" | cut -f1)
limit_kib=$((limit_gib * 1024 * 1024))
echo "cargo-gc: $target is $((size_kib / 1024)) MiB, limit ${limit_gib} GiB"
if [ "$size_kib" -gt "$limit_kib" ]; then
    cargo clean
    echo "cargo-gc: cleaned $target"
fi
