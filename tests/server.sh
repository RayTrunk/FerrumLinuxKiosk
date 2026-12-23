#!/usr/bin/env bash
# Local test server for the QEMU VM. Runs in the foreground, Ctrl+C stops it.
# Uses server/ with its own test certificates and passwords, which stay in <directory>.
set -euo pipefail

DIR="${1:?Usage: server.sh <directory> [device ID]}"
DEVICE="${2:-FLK-123456}"
TENANT="test"
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CONFIG="${DIR}/mosquitto/config"
CERTS="${CONFIG}/certs"

mkdir -p "${CERTS}" "${DIR}/api"
cp "${REPO}/server/docker-compose.yml" "${DIR}/"
cp "${REPO}"/server/api/{app.py,Dockerfile,requirements.txt} "${DIR}/api/"
# Bind to localhost only, so the test server is not visible in the LAN.
sed -E 's/^(listener [0-9]+)$/\1 127.0.0.1/' "${REPO}/server/mosquitto/config/mosquitto.conf" > "${CONFIG}/mosquitto.conf"
# With networkingMode=mirrored, Windows cannot reach published Docker ports but can reach the host network.
cat > "${DIR}/docker-compose.override.yml" <<'EOF'
services:
  mosquitto:
    network_mode: host
    ports: !reset []
  api:
    network_mode: host
    ports: !reset []
    command: ["uvicorn", "app:app", "--host", "127.0.0.1", "--port", "8080"]
    environment:
      MQTT_HOST: 127.0.0.1
EOF
sed "s|tenant-a|${TENANT}|g; s|FLK-A1B2C3|${DEVICE}|g" "${REPO}/server/mosquitto/config/acl.example" > "${CONFIG}/acl"

if [[ ! -f "${CERTS}/server.crt" ]]; then
  # Python 3.13 on the box rejects a CA without keyUsage.
  openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=FLK Test CA" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -keyout "${CERTS}/ca.key" -out "${CERTS}/ca.crt" 2>/dev/null
  # 10.0.2.2 is the Windows host as seen from the VM.
  openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=flk-test-server" \
    -CA "${CERTS}/ca.crt" -CAkey "${CERTS}/ca.key" \
    -addext "basicConstraints=critical,CA:FALSE" \
    -addext "subjectAltName=IP:10.0.2.2,IP:127.0.0.1,DNS:localhost" \
    -keyout "${CERTS}/server.key" -out "${CERTS}/server.crt" 2>/dev/null
fi

for name in api-key server-password device-token; do
  [[ -f "${DIR}/${name}" ]] || openssl rand -hex 24 > "${DIR}/${name}"
done
printf 'FLK_API_KEY=%s\nMQTT_ADMIN_PASS=%s\n' "$(<"${DIR}/api-key")" "$(<"${DIR}/server-password")" > "${DIR}/test.env"

docker run --rm -i -v "${CONFIG}:/config" eclipse-mosquitto:2 sh -c '
  rm -f /config/passwd; mosquitto_passwd -b -c /config/passwd flk-server "$1" && mosquitto_passwd -b /config/passwd "$2" "$3"
' _ "$(<"${DIR}/server-password")" "${DEVICE}" "$(<"${DIR}/device-token")" < /dev/null

TTY=()
if [[ -t 0 ]]; then TTY=(-t); fi
# Compose from the Docker image, so WSL does not need the plugin.
exec docker run --rm -i "${TTY[@]}" -v /var/run/docker.sock:/var/run/docker.sock -v "${DIR}:${DIR}" -w "${DIR}" \
  docker:cli compose -p flk-test --env-file test.env up --build
