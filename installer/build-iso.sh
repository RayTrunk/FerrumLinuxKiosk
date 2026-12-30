#!/usr/bin/env bash
# Ferrum Linux Kiosk (FLK)
# Builds the USB installer from the netinst ISO of Debian 13.
# Usage: build-iso.sh [--unattended] <debian-13-netinst-amd64.iso> [output.iso]
# With --unattended the installation starts by itself and erases the disk without asking.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
WORK_DIR="${WORK_DIR:-/tmp/flk-iso-build}"
UNATTENDED=0
if [[ "${1:-}" == "--unattended" ]]; then
  UNATTENDED=1
  shift
fi
DEBIAN_ISO="${1:-}"

if [[ -z "${DEBIAN_ISO}" || ! -f "${DEBIAN_ISO}" ]]; then
  echo "Usage: $0 [--unattended] <debian-13-netinst-amd64.iso> [output.iso]"
  exit 1
fi
for cmd in xorriso cpio gzip rsync dpkg-deb grub-mkimage grub-mkfont; do
  command -v "${cmd}" >/dev/null 2>&1 || { echo "Missing required tool: ${cmd}"; exit 1; }
done
[[ -x "${REPO_ROOT}/dist/flk" ]] || { echo "dist/flk is missing, run app/build.sh first"; exit 1; }

VERSION="$("${REPO_ROOT}/dist/flk" --version)"
if [[ "${UNATTENDED}" -eq 1 ]]; then
  NAME="flk-${VERSION}-unattended-ERASES-THE-DISK.iso"
else
  NAME="flk-${VERSION}-installer.iso"
fi
OUTPUT_ISO="${2:-${REPO_ROOT}/${NAME}}"
ISO="${WORK_DIR}/iso"
GRUB="${ISO}/boot/grub"

echo "[FLK] Cleaning work directory: ${WORK_DIR}"
rm -rf "${WORK_DIR}"
mkdir -p "${ISO}" "${WORK_DIR}/initrd"

echo "[FLK] Extracting the Debian ISO..."
xorriso -osirrox on -indev "${DEBIAN_ISO}" -extract / "${ISO}"
chmod -R u+w "${ISO}"

echo "[FLK] Embedding FLK..."
mkdir -p "${ISO}/flk-payload"
rsync -a \
  --exclude '.git' \
  --exclude '.github' \
  --exclude '/docs' \
  --exclude '/server' \
  --exclude '/app' \
  --exclude '/tests' \
  --exclude '/out' \
  --exclude '__pycache__' \
  --exclude '*.iso' \
  "${REPO_ROOT}/" "${ISO}/flk-payload/"

echo "[FLK] Adding the screens and the answers to the installer..."
pushd "${WORK_DIR}/initrd" >/dev/null
gzip -dc "${ISO}/install.amd/initrd.gz" | cpio -id --quiet etc/inittab
echo '::respawn:/usr/bin/flk installer screen' >> etc/inittab
cp "${SCRIPT_DIR}/preseed.cfg" preseed.cfg
cp -R "${SCRIPT_DIR}/initrd/." .
chmod 755 usr/lib/*/*
install -Dm755 "${REPO_ROOT}/dist/flk" usr/bin/flk
# The kernel unpacks concatenated archives. Repacking the initrd would need root for its device nodes.
find . -mindepth 1 | cpio -o -H newc --quiet -R 0:0 | gzip -9 >> "${ISO}/install.amd/initrd.gz"
popd >/dev/null

echo "[FLK] Making the start menu..."
# Other ways to start and the checksums of the original ISO
rm -rf "${ISO}/isolinux" "${ISO}/install.amd/gtk" "${ISO}/install.amd/xen" "${GRUB}/theme" "${ISO}/md5sum.txt"
mkdir -p "${GRUB}/flk"
cp "${SCRIPT_DIR}"/theme/* "${GRUB}/flk/"
for font in Regular-20 Regular-26 Bold-26 Bold-40; do
  grub-mkfont -n FLK -s "${font#*-}" -o "${GRUB}/flk/${font,,}.pf2" "${REPO_ROOT}/app/assets/B612-${font%-*}.otf"
done
EXTRA=""
[[ "${UNATTENDED}" -eq 0 ]] || EXTRA="flk.unattended"
sed "s/ @EXTRA@/${EXTRA:+ ${EXTRA}}/" "${SCRIPT_DIR}/grub.cfg" > "${GRUB}/grub.cfg"
if [[ "${UNATTENDED}" -eq 1 ]]; then
  sed -i 's/^set default=0/set default=1/; s/^set timeout=30/set timeout=10/' "${GRUB}/grub.cfg"
  sed -i 's/"Starts from the disk in %d seconds"/"Erases the disk and installs in %d seconds"/' "${GRUB}/flk/theme.txt"
fi

# GRUB for PCs with a BIOS comes from the packages on the ISO. Debian itself uses another program there.
packages=("${ISO}"/pool/main/g/grub2/grub-pc-bin_*_amd64.deb)
dpkg-deb -x "${packages[0]}" "${WORK_DIR}/grub-pc"
PC="${WORK_DIR}/grub-pc/usr/lib/grub/i386-pc"
mkdir -p "${GRUB}/i386-pc"
cp "${PC}"/*.mod "${PC}"/*.lst "${GRUB}/i386-pc/"
grub-mkimage -O i386-pc-eltorito -d "${PC}" -p /boot/grub -o "${GRUB}/i386-pc/eltorito.img" biosdisk iso9660

echo "[FLK] Writing ${OUTPUT_ISO}"
xorriso -as mkisofs \
  -r -J -joliet-long -l \
  -V "FLK_INSTALLER" \
  --grub2-mbr "${PC}/boot_hybrid.img" \
  --protective-msdos-label \
  -b boot/grub/i386-pc/eltorito.img \
  -c boot/boot.cat \
  -no-emul-boot -boot-load-size 4 -boot-info-table --grub2-boot-info \
  -eltorito-alt-boot \
  -e boot/grub/efi.img \
  -no-emul-boot -isohybrid-gpt-basdat \
  -o "${OUTPUT_ISO}" \
  "${ISO}"

echo "[FLK] Done: ${OUTPUT_ISO}"
echo "[FLK] Write to USB with: sudo dd if=${OUTPUT_ISO} of=/dev/sdX bs=4M status=progress oflag=sync"
