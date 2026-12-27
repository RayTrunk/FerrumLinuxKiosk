#!/usr/bin/env bash
# Ferrum Linux Kiosk (FLK)
# Builds an unattended bootable Debian 13 (Trixie) USB installer ISO with preseed + FLK payload.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
WORK_DIR="${WORK_DIR:-/tmp/flk-iso-build}"
DEBIAN_ISO="${1:-}"
OUTPUT_ISO="${2:-${REPO_ROOT}/flk-debian13-autoinstall.iso}"

if [[ -z "${DEBIAN_ISO}" || ! -f "${DEBIAN_ISO}" ]]; then
  echo "Usage: $0 <path-to-debian-13-netinst-amd64.iso> [output.iso]"
  exit 1
fi

for cmd in xorriso cpio gzip rsync; do
  command -v "${cmd}" >/dev/null 2>&1 || { echo "Missing required tool: ${cmd}"; exit 1; }
done

[[ -f "${REPO_ROOT}/dist/flk" ]] || { echo "dist/flk is missing, run app/build.sh first"; exit 1; }

echo "[FLK] Cleaning work directory: ${WORK_DIR}"
rm -rf "${WORK_DIR}"
mkdir -p "${WORK_DIR}/iso" "${WORK_DIR}/initrd"

echo "[FLK] Extracting base Debian 13 ISO..."
xorriso -osirrox on -indev "${DEBIAN_ISO}" -extract / "${WORK_DIR}/iso"
chmod -R u+w "${WORK_DIR}/iso"

echo "[FLK] Embedding FLK payload..."
mkdir -p "${WORK_DIR}/iso/flk-payload"
rsync -a \
  --exclude '.git' \
  --exclude '.github' \
  --exclude 'docs' \
  --exclude 'server' \
  --exclude 'app' \
  --exclude 'tests' \
  --exclude '__pycache__' \
  --exclude '*.iso' \
  "${REPO_ROOT}/" "${WORK_DIR}/iso/flk-payload/"

echo "[FLK] Injecting preseed.cfg into initrd..."
pushd "${WORK_DIR}/initrd" >/dev/null
cp "${SCRIPT_DIR}/preseed.cfg" preseed.cfg
# The kernel unpacks concatenated archives. Repacking the initrd would need root for its device nodes.
echo preseed.cfg | cpio -H newc -o --quiet | gzip -9 >> "${WORK_DIR}/iso/install.amd/initrd.gz"
popd >/dev/null

echo "[FLK] Configuring unattended boot entries (BIOS & UEFI)..."
if [[ -f "${WORK_DIR}/iso/boot/grub/grub.cfg" ]]; then
  cat > "${WORK_DIR}/iso/boot/grub/grub.cfg" <<'EOF'
set default=0
set timeout=3
menuentry "FLK - Ferrum Linux Kiosk (Unattended Install)" {
  linux /install.amd/vmlinuz auto=true priority=critical preseed/file=/preseed.cfg quiet ---
  initrd /install.amd/initrd.gz
}
EOF
fi

if [[ -f "${WORK_DIR}/iso/isolinux/isolinux.cfg" ]]; then
  cat > "${WORK_DIR}/iso/isolinux/isolinux.cfg" <<'EOF'
DEFAULT flk
TIMEOUT 30
PROMPT 0
LABEL flk
  MENU LABEL FLK - Ferrum Linux Kiosk (Unattended Install)
  KERNEL /install.amd/vmlinuz
  APPEND auto=true priority=critical preseed/file=/preseed.cfg vga=788 initrd=/install.amd/initrd.gz --- quiet
EOF
fi

echo "[FLK] Rebuilding hybrid bootable ISO: ${OUTPUT_ISO}"
# Reuse the isohybrid boot code of the Debian ISO, without it a USB stick does not boot.
dd if="${DEBIAN_ISO}" of="${WORK_DIR}/isohdpfx.bin" bs=1 count=432 status=none
xorriso -as mkisofs \
  -r -J -joliet-long -l \
  -V "FLK_DEBIAN13" \
  -isohybrid-mbr "${WORK_DIR}/isohdpfx.bin" \
  -b isolinux/isolinux.bin \
  -c isolinux/boot.cat \
  -no-emul-boot -boot-load-size 4 -boot-info-table \
  -eltorito-alt-boot \
  -e boot/grub/efi.img \
  -no-emul-boot -isohybrid-gpt-basdat \
  -o "${OUTPUT_ISO}" \
  "${WORK_DIR}/iso"

echo "[FLK] Done: ${OUTPUT_ISO}"
echo "[FLK] Write to USB with: sudo dd if=${OUTPUT_ISO} of=/dev/sdX bs=4M status=progress oflag=sync"
