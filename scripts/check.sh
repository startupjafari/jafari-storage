#!/usr/bin/env bash
# Compact compiler diagnostics for the workspace (development helper).
set -uo pipefail
source "$HOME/.cargo/env" 2>/dev/null || true
cargo "${1:-build}" --message-format=short "${@:2}" 2>&1 \
  | grep -E "^(crates|services|tests)/.*: (error|warning)|^error(\[|:)" \
  | grep -v "Cargo.toml" | head -${LINES_MAX:-60}
exit 0
