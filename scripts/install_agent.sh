#!/usr/bin/env bash
# install_agent.sh - copy a locally built hunter-agent onto a probe host.
# Usage: ./scripts/install_agent.sh <ssh-host> [binary-path]
set -euo pipefail

HOST="${1:?usage: install_agent.sh <ssh-host> [binary-path]}"
BIN="${2:-target/release/hunter-agent}"

[ -f "$BIN" ] || { echo "binary not found: $BIN (build with: cargo build --release -p hunter-agent)"; exit 1; }

scp "$BIN" "$HOST:/tmp/hunter-agent"
ssh "$HOST" 'sudo mv /tmp/hunter-agent /opt/hunter-agent && sudo chmod +x /opt/hunter-agent && sudo systemctl restart hunter-agent 2>/dev/null || echo "installed to /opt/hunter-agent"'
echo "done"
