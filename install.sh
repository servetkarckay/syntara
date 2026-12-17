#!/usr/bin/env bash
# Build Syntara and install the binary plus the OpenCode MCP registration.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OPENCODE_CONFIG="${OPENCODE_CONFIG_DIR:-$HOME/.config/opencode}"
STATE_HOME="${SYNTARA_HOME:-$HOME/.syntara}"

export PATH="$HOME/.cargo/bin:$PATH"

echo "[1/5] Building syntara (release)..."
cargo build --release --manifest-path "$REPO/Cargo.toml"

echo "[2/5] Installing binary to $OPENCODE_CONFIG/bin"
mkdir -p "$OPENCODE_CONFIG/bin"
install -m 755 "$REPO/target/release/syntara" "$OPENCODE_CONFIG/bin/syntara"

echo "[3/5] Installing command symlink on PATH (if writable)"
if [ -d /usr/local/bin ] && [ -w /usr/local/bin ]; then
  ln -sf "$OPENCODE_CONFIG/bin/syntara" /usr/local/bin/syntara
fi

echo "[4/5] Initializing state directory at $STATE_HOME"
mkdir -p "$STATE_HOME"
"$OPENCODE_CONFIG/bin/syntara" init

echo "[5/5] Registering Syntara MCP server in $OPENCODE_CONFIG/opencode.json"
"$OPENCODE_CONFIG/bin/syntara" install --config-dir "$OPENCODE_CONFIG" --bin "$OPENCODE_CONFIG/bin/syntara"

echo "Done. Try: syntara doctor  or ask OpenCode to use syntara_find_symbol."
