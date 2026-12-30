#!/usr/bin/env bash
# Builds app/ and runs its browser tests in a container with Debian's Chromium.
# Usage: tests/browser.sh [test name filter]
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
docker build -q -t flk-chromium -f tests/chromium.Dockerfile . >/dev/null
test_binary="$(cd app && cargo test --test browser --no-run --message-format=json 2>/dev/null \
  | grep -o '"executable":"[^"]*/browser-[^"]*"' | tail -1 | cut -d'"' -f4)"
[[ -x "${test_binary}" ]] || { (cd app && cargo test --test browser --no-run); exit 1; }
# Chromium's own sandbox needs user namespaces, which Docker's default seccomp profile blocks.
docker run --rm --security-opt seccomp=unconfined --shm-size=1g -e FLK_TEST_BROWSER=/usr/bin/chromium \
  -v "${test_binary}:/browser-tests:ro" flk-chromium timeout 100 /browser-tests --test-threads=6 "$@" \
  2> >(grep -v "dbus/bus.cc" >&2)
