# FLK – Ferrum Linux Kiosk

Minimal **x86 digital signage kiosk OS** that survives power loss. It is based on **Debian 13 (Trixie, no desktop)** and shows a web page in **Chromium**, with a **Plymouth boot logo**, **read-only root filesystem (`overlayfs`)**, **hardware and software watchdog**, **nightly security updates** and a **management website to host yourself**.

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
| **Remote management** | Website with all devices and pictures of their screens, in one container. New devices connect with a code. MQTT over TLS, REST API for other programs |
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
│   ├── Dockerfile, docker-compose.yml
│   └── api/                          # Website, REST API, and the MQTT broker it runs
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

### 3. Host the management website
Needs Docker, nothing else:
```bash
cd server
docker compose up -d --build
```
1. Open `https://<address of the server>:8443` within 30 minutes and set the password. The server makes its own certificate, so the browser warns once.
2. Choose "Add device". The website shows its address and a code of six digits.
3. On the device, open the settings (Ctrl+Alt+S, or hold the top left corner for 5 seconds), then "Device", "Connect to a server", and type both. Or as root: `flk ctl connect <address>:8443 <code>`.

The devices need the ports 8443 (only to connect) and 8883. Set these in `server/.env` if needed:

| Variable | Meaning |
|---|---|
| `FLK_HOST` | Names or addresses for the certificate of the website, separated by spaces |
| `FLK_WEB_TLS=false` | The website speaks HTTP, for a reverse proxy that provides HTTPS. Do not make it reachable without one, signing in does not work then. |
| `FLK_API_KEY` | Allows other programs to use the API with the header `X-API-Key` |

**Backup:** "Account", "Download backup" returns one file with all devices, names and credentials, so keep it safe. To restore it, stop the server and put the file into the volume as `flk.db`:
```bash
docker compose stop
docker compose run --rm --no-deps -v "$PWD/flk-2026-12-26.db:/backup.db:ro" flk sh -c 'cat /backup.db > /data/flk.db'
docker compose start
```

**Forgotten password:** this lets you set a new one, the devices stay:
```bash
docker compose exec flk python -c 'import sqlite3; d = sqlite3.connect("/data/flk.db"); d.execute("DELETE FROM meta WHERE key = \'password\'"); d.execute("DELETE FROM session"); d.commit()'
docker compose restart
```

**How a device connects:** both sides prove with SPAKE2 that they know the code, without revealing it. An attacker in between gets one guess per attempt, and five wrong attempts end the code. Then the device receives its own password and the certificate authority of the server, and accepts nothing else from then on. Every device can only read and write its own topics.

**Pictures of the screens** are taken only while somebody has the website open, at most 960 pixels wide. Only the latest one per device is kept, and only in memory. It shows everything that is on the screen, also what a visitor is typing.

**API:** all paths are listed in `/openapi.json`. The website uses the tenant `default`.
- `PUT /api/v1/tenants/default/devices/<device_id>/config` changes settings, `POST …/cmd` sends a command. Both return an `id`.
- `GET …/acks/<id>` returns the result (for example of `logs`), 404 while there is none. The last 50 per device are kept in memory.
- `GET …/screenshot` returns the picture that the command `screenshot` has taken.
- Settings for a device that is offline are collected until it confirms them.

### 4. Tests
```bash
sudo apt install -y python3-pytest python3-paho-mqtt python3-fastapi python3-httpx python3-uvicorn python3-spake2 python3-cryptography mosquitto shellcheck
sudo apt install -y chromium chromium-driver python3-selenium python3-pil     # for the tests of the website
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
- `flk/<tenant>/<device_id>/config` *(retained)*: `player_url`, `resolution`, `rotation`, `display_power` (`on`/`off`/`schedule`), `schedule` (`dark_start`/`dark_end`/`days`), `display_off_method` (`auto`/`signal`/`cec`/`black`), `display_ddc`, `volume`, `muted`, `audio_output` (`auto`/`hdmi`/`analog`), `local_volume_keys`, `osk` (`auto`/`on`/`off`), `osk_layout` (`en`/`de`), `language` (`en`/`de`), `cookie_banner` (`off`/`reject`/`accept`), `save_passwords`, `av1`, `engine`, and `mode` for Cog
- `flk/<tenant>/<device_id>/cmd`: `set_volume` (`value`), `volume_up`, `volume_down` (`step`), `mute`, `unmute`, `display_on`, `display_off`, `reload`, `restart_browser`, `identify` (`seconds`), `set_pin` (`pin`), `screenshot`, `update_now`, `logs`, `ping`, `reboot`
- `flk/<tenant>/<device_id>/cmd/ack`: acknowledgement and result

Notes:
- Invalid fields in `config` are not applied. The acknowledgement names them in `rejected`, and `ok` is false.
- Devices with older software ignore settings they do not know and report unknown commands as failed.
- A `config` replaces the stored one, so a device that was offline only gets the last message. The included server therefore repeats what has not been confirmed.
- An `id` in `config` is optional. The acknowledgement repeats it, and a stored message with a new `id` counts completely.
- Commands are not settings: `set_volume`, `mute` and `unmute` apply until that setting changes or the device restarts.
- The broker sends the last `config` again on every connection. This does not undo a change made on the device.
- While the display is off, sound is off as well.
- `display_on` and `display_off` apply until the schedule switches, `display_power` or `schedule` changes, or the device restarts.
- `days` (0 = Monday) is the day on which the dark window starts. Friday 22:00 to 06:00 therefore ends early on Saturday.
- `language` is the language of the status screen, the settings screen and the on-screen keyboard. It does not change the language that pages are shown in.
- `rotation` matches a monitor that is turned clockwise. `resolution` is `auto` or a mode from `display_modes`, for example `1920x1080@50`. If the display does not offer it, the current one stays and the acknowledgement says so.

## Cookie banners

With `cookie_banner=reject` or `accept`, the device answers cookie banners by itself. It knows the banners of more than 2000 services and websites, and recognizes many others by their text.

- `reject` declines everything that is not necessary. It is usually enough, because the banner disappears and the page tracks less.
- `accept` agrees to everything. It is needed only if parts of the page are missing otherwise, such as maps or embedded videos. The operator of the device agrees here, not the visitor in front of it.
- A banner that is not recognized stays on screen. Answer it once with a mouse or keyboard, the page then remembers it.
- If a page loads again after every answer and keeps asking, the device leaves it alone for ten minutes.
- Changing the setting restarts the browser.

`app/cookies/update.sh <version>` brings newer rules from [autoconsent](https://github.com/duckduckgo/autoconsent).

## License

Copyright (C) 2026 RayTrunk

FLK, including the management server, is free software under the [GNU Affero General Public License v3.0](LICENSE) (`AGPL-3.0-only`). It comes without any warranty. If you run a modified version of the server for others over a network, you have to offer them its source code.

Debian and the packages installed with FLK keep their own licenses. The font B612 in `app/assets` is licensed under the SIL Open Font License, see `app/assets/B612-LICENSE.txt`. `app/cookies/consent.js` and `app/cookies/rules.txt` contain autoconsent by DuckDuckGo under the Mozilla Public License 2.0, see `app/cookies/LICENSE-autoconsent.txt`.
