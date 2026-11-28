#!/usr/bin/env bash
# lsp-tools installer. Installs the warm-daemon client, the server registry and
# the Rust hook into the user's XDG directories. Never overwrites an existing
# servers.json.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="${XDG_BIN_HOME:-$HOME/.local/bin}"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}/lsp-tools"
CONF="${XDG_CONFIG_HOME:-$HOME/.config}/lsp-tools"

command -v bun >/dev/null 2>&1 || { echo "error: bun not found — https://bun.sh" >&2; exit 1; }
command -v cargo >/dev/null 2>&1 || { echo "error: cargo not found — https://rustup.rs" >&2; exit 1; }

mkdir -p "$BIN" "$DATA" "$CONF"

echo "== client =="
cp "$ROOT/daemon/lsp-diag.ts" "$ROOT/daemon/lsp-daemon.ts" "$ROOT/daemon/package.json" "$DATA/"
[ -f "$ROOT/daemon/package-lock.json" ] && cp "$ROOT/daemon/package-lock.json" "$DATA/"
[ -f "$ROOT/daemon/bun.lock" ] && cp "$ROOT/daemon/bun.lock" "$DATA/"
chmod +x "$DATA/lsp-diag.ts" "$DATA/lsp-daemon.ts"
( cd "$DATA" && bun install >/dev/null )
ln -sf "$DATA/lsp-diag.ts" "$BIN/lsp-diag"

echo "== registry =="
if [ -f "$CONF/servers.json" ]; then
  echo "kept existing $CONF/servers.json"
else
  cp "$ROOT/servers.json" "$CONF/servers.json"
  echo "installed $CONF/servers.json"
fi

echo "== hook =="
( cd "$ROOT/gate" && cargo build --release --quiet )
install -m 0755 "$ROOT/gate/target/release/lsp-gate" "$BIN/lsp-gate"

echo
echo "done:"
echo "  $BIN/lsp-diag"
echo "  $BIN/lsp-gate"
echo "  $CONF/servers.json"
echo
echo "try: lsp-diag --list && lsp-gate status"
