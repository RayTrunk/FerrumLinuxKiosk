#!/usr/bin/env bash
# FLK – Ferrum Linux Kiosk
# Idempotent installer for Debian 13 (Trixie) Minimal.
# Can run directly on an installed Debian 13 host or via preseed late_command (--from-installer).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
FROM_INSTALLER=0
ENABLE_RO=1

for arg in "$@"; do
  case "${arg}" in
    --from-installer) FROM_INSTALLER=1 ;;
    --no-ro) ENABLE_RO=0 ;;
  esac
done

echo "[FLK] Starting Ferrum Linux Kiosk installation..."

# 1. Install packages when not called from preseed late_command
if [[ "${FROM_INSTALLER}" -eq 0 ]]; then
  export DEBIAN_FRONTEND=noninteractive
  apt-get update
  apt-get install -y --no-install-recommends \
    sudo curl jq ca-certificates chrony \
    unattended-upgrades apt-listchanges \
    chromium chromium-sandbox sway vainfo wireplumber \
    cog \
    gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad \
    gstreamer1.0-libav gstreamer1.0-vaapi \
    mesa-va-drivers intel-media-va-driver libgl1-mesa-dri \
    alsa-utils pipewire-audio \
    weston wvkbd \
    plymouth plymouth-themes librsvg2-bin \
    fonts-b612 fonts-dejavu-core fonts-noto-color-emoji \
    python3 python3-paho-mqtt python3-requests python3-yaml python3-psutil \
    ddcutil v4l-utils smartmontools zram-tools \
    network-manager wpasupplicant \
    watchdog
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
# Keep owner and mode of the existing system directories.
cp -R --no-preserve=mode,ownership "${REPO_ROOT}/rootfs/etc/." /etc/
cp -R --no-preserve=mode,ownership "${REPO_ROOT}/rootfs/usr/." /usr/
chmod +x /usr/local/sbin/flk-*

# 5. Copy default config into persistent /data/config (do not overwrite existing)
if [[ ! -f /data/config/flk.conf ]]; then
  cp "${REPO_ROOT}/rootfs/etc/flk/flk.conf" /data/config/flk.conf
fi
rm -f /etc/flk/flk.conf
ln -sf /data/config/flk.conf /etc/flk/flk.conf

# 6. Install flk-agent
mkdir -p /opt/flk-agent
cp -R --no-preserve=mode,ownership "${REPO_ROOT}/agent/." /opt/flk-agent/

if [[ -f "${REPO_ROOT}/dist/flk" ]]; then
  install -Dm755 "${REPO_ROOT}/dist/flk" /usr/lib/flk/flk
else
  echo "[FLK] Warning: dist/flk is missing (run app/build.sh), the kiosk will use Cog."
fi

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
  update-grub || true
fi

# 11. Enable FLK services & nightly security update timer
systemctl daemon-reload
systemctl enable \
  flk-identity.service \
  flk-kiosk.service \
  flk-agent.service \
  flk-maintenance.timer \
  flk-rescue-check.service \
  chrony.service \
  NetworkManager.service
# flk-maintenance replaces these. With the overlay they would only fill the RAM.
systemctl mask apt-daily.timer apt-daily-upgrade.timer

# 12. Optional Read-Only RootFS with OverlayFS initramfs hook
if [[ "${ENABLE_RO}" -eq 1 ]]; then
  /usr/local/sbin/flk-ro-setup --enable || echo "[FLK] Warning: RO overlay setup deferred until next manual run."
fi

echo "[FLK] Ferrum Linux Kiosk installation completed."
