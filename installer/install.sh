#!/usr/bin/env bash
# Ferrum Linux Kiosk (FLK)
# Idempotent installer for Debian 13 (Trixie) Minimal.
# Can run directly on an installed Debian 13 host or via preseed late_command (--from-installer).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
FROM_INSTALLER=0
ENABLE_RO=1

# The entry in the boot menu of the firmware. Updates of GRUB leave it alone from now on.
name_boot_entry() {
  local entry disk part
  part="$(findmnt -no SOURCE /boot/efi)"
  disk="/dev/$(lsblk -ndo PKNAME "${part}")"
  entry="$(efibootmgr | sed -n 's/^Boot\([0-9A-F]\{4\}\)\*\? debian\b.*/\1/p' | head -1)"
  [[ -n "${entry}" ]] || return 1
  efibootmgr -q -c -d "${disk}" -p "$(cat "/sys/class/block/${part#/dev/}/partition")" \
    -L "Ferrum Linux Kiosk" -l '\EFI\debian\shimx64.efi' || return 1
  efibootmgr -q -b "${entry}" -B
  echo 'grub-efi-amd64 grub2/update_nvram boolean false' | debconf-set-selections
}

for arg in "$@"; do
  case "${arg}" in
    --from-installer) FROM_INSTALLER=1 ;;
    --no-ro) ENABLE_RO=0 ;;
  esac
done

if [[ ! -f "${REPO_ROOT}/dist/flk" ]]; then
  echo "[FLK] dist/flk is missing, run app/build.sh first." >&2
  exit 1
fi
echo "[FLK] Starting Ferrum Linux Kiosk installation..."

# 1. Install packages when not called from preseed late_command
if [[ "${FROM_INSTALLER}" -eq 0 ]]; then
  export DEBIAN_FRONTEND=noninteractive
  apt-get update
  mapfile -t packages < "${REPO_ROOT}/rootfs/usr/share/flk/packages"
  apt-get install -y --no-install-recommends "${packages[@]}"
fi

# 2. Dedicated unprivileged kiosk user (no sudo!)
if ! id -u kiosk >/dev/null 2>&1; then
  useradd -m -d /home/kiosk -s /usr/sbin/nologin -G video,render,input,audio kiosk
fi

# 3. Ensure persistent /data layout
mkdir -p /data/{kiosk,config,certs,state,logs}
chown -R kiosk:kiosk /data/kiosk
chmod 700 /data/certs

# 4. Copy rootfs overlay files
# Drop the symlink first, cp would write the defaults through it into /data/config.
rm -f /etc/flk/flk.conf
# This was a link to the program, which cp would overwrite.
rm -f /usr/local/sbin/flk
# Keep owner and mode of the existing system directories.
cp -R --no-preserve=mode,ownership "${REPO_ROOT}/rootfs/etc/." /etc/
cp -R --no-preserve=mode,ownership "${REPO_ROOT}/rootfs/usr/." /usr/
chmod +x /usr/local/sbin/flk /usr/local/sbin/flk-*

# 5. Copy default config into persistent /data/config (do not overwrite existing)
if [[ ! -f /data/config/flk.conf ]]; then
  cp "${REPO_ROOT}/rootfs/etc/flk/flk.conf" /data/config/flk.conf
fi
rm -f /etc/flk/flk.conf
ln -sf /data/config/flk.conf /etc/flk/flk.conf

# 6. Install the flk program
install -Dm755 "${REPO_ROOT}/dist/flk" /usr/lib/flk/flk
# Versions from earlier updates may be older than this one.
rm -rf /data/flk/app
# Parts of older versions that flk replaces
rm -rf /opt/flk-agent /usr/local/sbin/flk-display-ctl

# 7. Render FLK boot logo SVG -> PNG for Plymouth & fallback screen
cp "${REPO_ROOT}/assets/flk-boot-logo.svg" /usr/share/flk/fallback/flk-boot-logo.svg
cp "${REPO_ROOT}/assets/flk-boot-logo.svg" /usr/share/plymouth/themes/flk/flk-boot-logo.svg
if command -v rsvg-convert >/dev/null 2>&1; then
  rsvg-convert -w 1920 -h 1080 "${REPO_ROOT}/assets/flk-boot-logo.svg" \
    -o /usr/share/plymouth/themes/flk/splash.png
fi
plymouth-set-default-theme -R flk || true

# 8. Bind-mount /home/kiosk -> /data/kiosk in /etc/fstab (idempotent)
if ! grep -q '/data/kiosk /home/kiosk' /etc/fstab; then
  echo '/data/kiosk /home/kiosk none bind,nofail 0 0' >> /etc/fstab
fi

# 9. Harden console switching & Ctrl+Alt+Del
systemctl mask ctrl-alt-del.target || true
mkdir -p /etc/systemd/logind.conf.d
cat > /etc/systemd/logind.conf.d/flk-kiosk.conf <<'EOF'
[Login]
NAutoVTs=1
ReserveVT=0
EOF

# 10. Configure silent GRUB boot with Plymouth
if [[ -f /etc/default/grub ]]; then
  sed -i 's/^GRUB_TIMEOUT=.*/GRUB_TIMEOUT=1/' /etc/default/grub
  if ! grep -q 'splash' /etc/default/grub; then
    sed -i 's/^GRUB_CMDLINE_LINUX_DEFAULT="\(.*\)"/GRUB_CMDLINE_LINUX_DEFAULT="\1 quiet splash loglevel=3 rd.systemd.show_status=auto vt.global_cursor_default=0"/' /etc/default/grub
  fi
  # The packages of GRUB need the original name to find their files, only the menu gets the new one.
  if ! grep -q 'Ferrum Linux Kiosk' /etc/default/grub; then
    echo 'case "$0" in *grub-mkconfig) GRUB_DISTRIBUTOR="Ferrum Linux Kiosk" ;; esac' >> /etc/default/grub
  fi
  update-grub || true
fi
printf 'Ferrum Linux Kiosk \\n \\l\n\n' > /etc/issue
# Only for the time of the installation
rm -f /etc/apt/apt.conf.d/00flk-installer
if [[ "${FROM_INSTALLER}" -eq 1 && -d /sys/firmware/efi ]]; then
  name_boot_entry || echo "[FLK] Warning: the boot entry keeps its name."
fi

# 11. Enable FLK services & nightly security update timer
systemctl daemon-reload
mapfile -t units < /usr/share/flk/units
systemctl enable "${units[@]}"
# flk-maintenance replaces these. With the overlay they would only fill the RAM.
systemctl mask apt-daily.timer apt-daily-upgrade.timer

# Lets the first update of the browser be taken back
/usr/local/sbin/flk-browser keep || echo "[FLK] Warning: the packages of Chromium could not be kept."

# 12. Optional Read-Only RootFS with OverlayFS initramfs hook
if [[ "${ENABLE_RO}" -eq 1 ]]; then
  /usr/local/sbin/flk-ro-setup --enable || echo "[FLK] Warning: RO overlay setup deferred until next manual run."
fi

echo "[FLK] Ferrum Linux Kiosk installation completed."
