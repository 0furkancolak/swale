#!/bin/bash
# Checks on a Mac or on Linux that Swale compiles for Windows. It links nothing and runs nothing.
# Needs mingw-w64 in PATH and `rustup target add x86_64-pc-windows-gnu`.
set -euo pipefail
cd "$(dirname "$0")/.."

command -v x86_64-w64-mingw32-gcc >/dev/null || { echo "mingw-w64 is not in PATH" >&2; exit 1; }
cargo check --target x86_64-pc-windows-gnu "$@"
