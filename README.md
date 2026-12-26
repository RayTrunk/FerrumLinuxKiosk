# FLK – Ferrum Linux Kiosk

Minimal **x86 digital signage kiosk OS** that survives power loss. It is based on **Debian 13 (Trixie, no desktop)** and shows a web page in **Chromium**, with a **Plymouth boot logo**, **read-only root filesystem (`overlayfs`)**, **hardware and software watchdog**, **nightly security updates** and **multi-tenant remote management over MQTT/HTTPS**.

![FLK boot logo](assets/flk-boot-logo.svg)

## Overview

| Feature | Implementation |
|---|---|
| **Browser** | Chromium on sway with VA-API (Intel/AMD), controlled by `flk session`. Shows the page set in `PLAYER_URL`, or the device ID and IP address if there is none |
| **Previous browser** | `ENGINE=cog`: Cog (WPE WebKit) with `MODE=drm` or `MODE=wayland-osk` (Weston + on-screen keyboard) |
| **Device naming** | Automatic: `FLK-<last 6 hex digits of the MAC>` (`flk-identity.service`) |
| **Power loss protection** | Read-only root filesystem with `overlayfs` (upper layer in RAM), persistent `/data` partition |
| **Watchdogs** | Hardware watchdog (`RuntimeWatchdogSec=30s`) + `systemd` auto-restart + `flk agent` reports to systemd |
| **Updates & reboot** | `unattended-upgrades` (security only) at `03:00` (+ up to 25 min jitter, only between `UPDATE_WINDOW_START` and `UPDATE_WINDOW_END`), safe with the read-only root + optional daily reboot |
| **Sound and display** | Volume, mute, output, resolution, rotation and dark hours change without restarting the browser |
| **On-screen keyboard** | German and English, appears for text fields when there is a touchscreen, above every page |
| **Local control** | Settings screen with a PIN, and `flk ctl` for root on the device |
| **Remote management** | Multi-tenant MQTT over TLS (`flk/<tenant>/<device_id>/...`) + FastAPI REST bridge |
| **Emergency reset** | A USB stick with `flk-reclaim.flag` clears pairing and certificates without a reinstall |

## Directory layout

```text
ferrum-linux-kiosk/
├── assets/
│   └── flk-boot-logo.svg             # 16:9 vector boot logo (FLK)
├── installer/
│   ├── preseed.cfg                   # Fully automated Debian 13 preseed
│   ├── build-iso.sh                  # Builds the bootable auto-install ISO (BIOS & UEFI)
│   └── install.sh                    # Idempotent installer (also runs directly on Debian 13)
├── rootfs/
│   ├── etc/flk/flk.conf              # Central kiosk configuration (persistent in /data/config)
│   ├── etc/apt/apt.conf.d/           # Security-only unattended-upgrades
│   ├── etc/systemd/system/           # flk-identity, flk-kiosk, flk-agent, maintenance.timer, rescue
│   ├── etc/systemd/system.conf.d/    # Hardware watchdog (30s)
│   ├── etc/systemd/journald.conf.d/  # Volatile logs in RAM (saves SSD writes)
│   ├── usr/local/sbin/               # flk-identity, flk-kiosk-start,
│   │                                 # flk-maintenance-update, flk-ro-setup, flk-root-exec,
│   │                                 # flk-rescue-check
│   └── usr/share/
│       ├── flk/fallback/index.html   # Local FLK fallback screen for network outages
│       └── plymouth/themes/flk/      # Silent boot splash theme
├── app/                              # Rust: browser session, status screen, agent and flk ctl
├── server/
│   ├── docker-compose.yml            # Mosquitto (TLS + ACL) + FastAPI management API
│   ├── mosquitto/config/             # Broker configuration & multi-tenant ACL example
│   └── api/                          # FastAPI REST <-> MQTT bridge
├── tests/                            # pytest: API, shell scripts; QEMU test scripts
└── docs/
    └── VERIFICATION.md               # Hardware acceptance & BIOS checklist
```

## Quick start

### 1. Build the bootable auto-install ISO (on a Linux build host)
```bash
# Once: https://rustup.rs and rustup target add x86_64-unknown-linux-musl
./app/build.sh
sudo apt install -y xorriso cpio gzip rsync
chmod +x installer/build-iso.sh installer/install.sh
./installer/build-iso.sh /path/to/debian-13-netinst-amd64.iso
```
Before a production build:
- Set `PLAYER_URL` in `rootfs/etc/flk/flk.conf` to your page. If it stays empty, the kiosk shows its ID and IP address.
- Sound is off by default. Set `MUTED="false"` there to switch it on.
- Replace the placeholder `!LOCKED!` in `installer/preseed.cfg` with a real SHA-512 hash (`mkpasswd -m sha-512`).

The installer uses German regional settings (locale, keyboard, time zone Europe/Berlin). Change them in `installer/preseed.cfg` if needed.

The ISO wipes the first fixed disk without asking. Removable media and the installation stick itself are skipped.

### 2. Or install directly on an existing minimal Debian 13
```bash
sudo ./installer/install.sh
# Optionally without the read-only overlay, for testing:
sudo ./installer/install.sh --no-ro
```

### 3. Start the central multi-tenant server
```bash
cd server
cp mosquitto/config/acl.example mosquitto/config/acl
# Put the TLS certificates into mosquitto/config/certs/ (your own CA as ca.crt) and create the password file:
# mosquitto_passwd -c mosquitto/config/passwd flk-server
# mosquitto_passwd mosquitto/config/passwd FLK-A1B2C3
# Required by the API, docker compose does not start without them:
echo "MQTT_ADMIN_PASS=<password of flk-server>" > .env
echo "FLK_API_KEY=$(openssl rand -hex 32)" >> .env
docker compose up -d --build
```

The API speaks unencrypted HTTP on port 8080. Put a reverse proxy with TLS in front of it for access from outside.

`GET /api/v1/tenants/<tenant>/devices/<device_id>/acks/<id>` returns the result of a command (for example `logs`). The `id` is part of the response to the command. The API keeps the last 50 results per device in memory.

The command `screenshot` asks the device for a picture of its screen, at most 960 pixels wide. When its result has arrived, `GET /api/v1/tenants/<tenant>/devices/<device_id>/screenshot` returns the JPEG. Only the latest one per device is kept, and only in memory. It shows everything that is on the screen, also what a visitor is typing.

### 4. Tests
```bash
sudo apt install -y python3-pytest python3-paho-mqtt python3-fastapi python3-httpx shellcheck
python3 -m pytest tests
(cd app && cargo test --lib --test agent)
./tests/browser.sh     # with real Chromium, needs Docker
FLK_TEST_SERVER=<directory> cargo test --test agent server     # in app/, with a running tests/server.sh <directory>
```

### 5. Try it in QEMU on Windows
Needs PowerShell 7.3, QEMU for Windows and, for the test server, Docker in WSL Debian:
```powershell
.\tests\vm.ps1 install     # once, needs the ISO from step 1
.\tests\vm.ps1 run
.\tests\box.ps1 server     # second terminal, stays open
.\tests\box.ps1 connect    # third terminal, once
.\tests\box.ps1 status
.\tests\box.ps1 config @{ rotation = 90 }
```

## Changing the read-only system

While the overlay is active, changes to `/` only reach the RAM. Make permanent changes with `flk-root-exec`, followed by a reboot:
```bash
sudo flk-root-exec apt-get install <package>
sudo reboot
```

## Settings screen

Press Ctrl+Alt+S, or hold the top left corner of a touchscreen for 5 seconds. A device without a page opens it without a PIN and asks for a new one, so it can be set up without a server. Once a page is running, a PIN is required:

```bash
sudo flk ctl set_pin 0815
```

After 5 wrong PINs it is locked for 5 minutes. The USB emergency reset also deletes the PIN. A new resolution or rotation returns to the old one after 15 seconds unless it is confirmed.

## Control on the device

```bash
sudo flk ctl status
sudo flk ctl set volume=30 muted=false rotation=90
sudo flk ctl set display_power=schedule 'schedule={"dark_start": "22:00", "dark_end": "06:00", "days": [0, 1, 2, 3, 4]}'
sudo flk ctl display_off
sudo flk ctl identify 30    # shows device ID and IP address over the page
sudo flk ctl screenshot /tmp/screen.jpg
```

`flk ctl set` changes the same settings as the `config` topic, all other words are commands as in the `cmd` topic.

## MQTT topics

- `flk/<tenant>/<device_id>/state` *(retained, LWT)*: status, IP, MAC, temperature, CPU/RAM, read-only state, display and its modes, sound, page and browser, last update
- `flk/<tenant>/<device_id>/config` *(retained)*: `player_url`, `resolution`, `rotation`, `display_power` (`on`/`off`/`schedule`), `schedule` (`dark_start`/`dark_end`/`days`), `display_off_method` (`auto`/`signal`/`cec`/`black`), `display_ddc`, `volume`, `muted`, `audio_output` (`auto`/`hdmi`/`analog`), `local_volume_keys`, `osk` (`auto`/`on`/`off`), `osk_layout` (`de`/`en`), `save_passwords`, `av1`, `engine`, and `mode` for Cog
- `flk/<tenant>/<device_id>/cmd`: `set_volume` (`value`), `volume_up`, `volume_down` (`step`), `mute`, `unmute`, `display_on`, `display_off`, `reload`, `restart_browser`, `identify` (`seconds`), `set_pin` (`pin`), `screenshot`, `update_now`, `logs`, `ping`, `reboot`
- `flk/<tenant>/<device_id>/cmd/ack`: acknowledgement and result

Notes:
- Invalid fields in `config` are not applied. The acknowledgement names them in `rejected`, and `ok` is false.
- Devices with older software ignore settings they do not know and report unknown commands as failed.
- A `config` replaces the stored one. A device that is offline only gets the last message, so send all settings that should differ from the device's own.
- Commands are not settings: `set_volume`, `mute` and `unmute` apply until that setting changes or the device restarts.
- The broker sends the last `config` again on every connection. This does not undo a change made on the device. A new message always counts.
- While the display is off, sound is off as well.
- `display_on` and `display_off` apply until the schedule switches, `display_power` or `schedule` changes, or the device restarts.
- `days` (0 = Monday) is the day on which the dark window starts. Friday 22:00 to 06:00 therefore ends early on Saturday.
- `rotation` matches a monitor that is turned clockwise. `resolution` is `auto` or a mode from `display_modes`, for example `1920x1080@50`. If the display does not offer it, the current one stays and the acknowledgement says so.

## License

Copyright (C) 2026 RayTrunk

FLK, including the management server, is free software under the [GNU Affero General Public License v3.0](LICENSE) (`AGPL-3.0-only`). It comes without any warranty. If you run a modified version of the server for others over a network, you have to offer them its source code.

Debian and the packages installed with FLK keep their own licenses. The font B612 in `app/assets` is licensed under the SIL Open Font License, see `app/assets/B612-LICENSE.txt`.
