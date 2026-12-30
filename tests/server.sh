#!/usr/bin/env bash
# Local test server, reachable from this computer only. Runs in the foreground, Ctrl+C stops it.
# The key for the API stays in <directory>, the data in the Docker volume flk-test-data.
set -euo pipefail

DIR="${1:?Usage: server.sh <directory>}"
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
umask 077
mkdir -p "${DIR}"
[[ -f "${DIR}/api-key" ]] || openssl rand -hex 24 > "${DIR}/api-key"
FLK_API_KEY="$(<"${DIR}/api-key")"
export FLK_API_KEY

docker build -q -t flk-server "${REPO}/server" > /dev/null
echo "https://localhost:8443"
# With networkingMode=mirrored, Windows cannot reach published Docker ports but can reach the host network.
exec docker run --rm --name flk-test-server --network host -v flk-test-data:/data \
  -e FLK_WEB_ADDRESS=127.0.0.1 -e FLK_MQTT_ADDRESS=127.0.0.1 -e FLK_API_KEY flk-server
