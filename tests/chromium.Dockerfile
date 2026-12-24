# Runs the browser tests of app/ against the Chromium that Debian ships.
FROM debian:13
RUN apt-get update && apt-get install -y --no-install-recommends chromium openssl ca-certificates fonts-b612 && useradd -m kiosk
COPY rootfs/etc/chromium/policies/managed/flk.json /etc/chromium/policies/managed/flk.json
USER kiosk
