#!/usr/bin/env bash
# Builds the files that devices load as an update, after app/build.sh.
# Usage: app/package.sh <folder> <private key>
set -euo pipefail
[[ $# -eq 2 ]] || { echo "Usage: $0 <folder> <private key>" >&2; exit 1; }
cd "$(dirname "${BASH_SOURCE[0]}")/.."
folder="$1" key="$2"

version="$(dist/flk --version)"
public="rootfs/usr/share/flk/update-key.pem"
if ! openssl pkey -in "${key}" -pubout | cmp -s - "${public}"; then
  echo "The private key does not belong to ${public}, devices would refuse the update." >&2
  exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT
install -m 755 dist/flk "${work}/flk"
cp -R rootfs "${work}/system"
mkdir -p "${folder}"
file="flk-${version}.tar.gz"
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$(git log -1 --format=%ct)" \
  -C "${work}" -cf - flk system | gzip -9n > "${folder}/${file}"

printf '{"version": "%s", "file": "%s", "sha256": "%s", "size": %s}\n' "${version}" "${file}" \
  "$(sha256sum "${folder}/${file}" | cut -d ' ' -f 1)" "$(stat -c %s "${folder}/${file}")" > "${folder}/flk-update.json"
openssl pkeyutl -sign -rawin -inkey "${key}" -in "${folder}/flk-update.json" -out "${folder}/flk-update.json.sig"
echo "[flk] ${folder}: version ${version}"
