#!/usr/bin/env bash
# Builds the static binary for the devices to dist/flk. Needs: rustup target add x86_64-unknown-linux-musl
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"
binary="$(cargo build --release --target x86_64-unknown-linux-musl --message-format=json \
  | grep -o '"executable":"[^"]*"' | tail -1 | cut -d'"' -f4)"
install -Dm755 "${binary}" ../dist/flk
echo "[flk] dist/flk $(../dist/flk --version)"
