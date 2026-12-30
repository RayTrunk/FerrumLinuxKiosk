# Ferrum Linux Kiosk (FLK)

FLK turns an x86 PC into a screen that shows one web page: a sign, a menu board, a room display. It is based on Debian 13, opens the page full screen in Chromium and survives having its plug pulled. You can manage all your screens from a website that you host yourself.

[Project website](https://raytrunk.github.io/FerrumLinuxKiosk/)

![Management website with six example screens](docs/images/overview.png)

## What it does

| | |
|---|---|
| Browser | Chromium on sway with hardware decoding through VA-API (Intel, AMD). It shows the page set in `PLAYER_URL`, or the device ID and IP address if there is none. |
| Network trouble | A running page stays on screen when the connection drops. If the page cannot be opened, the device says why and tries again. |
| Power loss | The root filesystem is read-only, with an `overlayfs` layer in RAM. Settings and logins are on a separate `/data` partition. |
| Watchdogs | The hardware watchdog restarts a frozen device after 30 seconds. `systemd` restarts services that crash or stop reporting. |
| Updates | Debian security updates and signed FLK updates are installed nightly from 03:00, only between `UPDATE_WINDOW_START` and `UPDATE_WINDOW_END`. If a new version of FLK or Chromium does not work, the device returns to the previous one. |
| Sound and display | Volume, output, resolution, rotation and dark hours change without restarting the browser. Sound is off until you switch it on. |
| On-screen keyboard | English and German. It appears for text fields when there is a touchscreen. |
| Control on site | A settings screen with a PIN, and `flk ctl` for root. |
| Remote control | A website with a picture of every screen, in one container. There is also a REST API and MQTT over TLS. |
| Emergency reset | A USB stick with a file named `flk-reclaim.flag` clears pairing and certificates without a new installation. |

| | |
|---|---|
| ![Rotation, resolution and dark hours of one device](docs/images/device.png) | ![Settings screen on the device](docs/images/settings.png) |
| One device on the management website | The settings screen on the device itself |
| ![On-screen keyboard below a search page](docs/images/keyboard.png) | ![Status screen when a page is not reachable](docs/images/unreachable.png) |
| The on-screen keyboard | What visitors see when the page is not reachable |

The screens show example content.

## Status

FLK is at version 0.7.0. Every [release](https://github.com/RayTrunk/FerrumLinuxKiosk/releases) contains an ISO for a USB stick. FLK is tested on real hardware, a PC with an Intel J4125 that was installed with an earlier ISO. The new installer of version 0.6.0 has been tested in QEMU so far, with UEFI, Secure Boot and BIOS.

Not tested on real hardware yet: the screens of the USB installer, touchscreens, switching a TV through CEC, monitors with DDC/CI, and several days of continuous operation.

## Installation

### 1. Install from a USB stick
Download the ISO from the [latest release](https://github.com/RayTrunk/FerrumLinuxKiosk/releases/latest), write it to a USB stick and start the PC from it. The installation needs a network cable with internet access and takes a few minutes.

- The start menu goes on with the disk after 30 seconds. A forgotten stick deletes nothing.
- "Install Ferrum Linux Kiosk" shows the disk and what is on it. **"Erase and install" deletes everything on that disk.** "Cancel" is selected and changes nothing.
- The stick itself, removable media and disks under 16 GB are not offered. With several disks, "Other disk" shows the next one.
- At the end, remove the stick. The device restarts and shows its ID and address.

To change the defaults, build the ISO yourself on Linux:
```bash
# Once: https://rustup.rs and rustup target add x86_64-unknown-linux-musl
./app/build.sh
sudo apt install -y xorriso cpio gzip rsync grub-common
./installer/build-iso.sh /path/to/debian-13-netinst-amd64.iso
```
Before a production build:
- Set `PLAYER_URL` in `rootfs/etc/flk/flk.conf` to your page. If it stays empty, the kiosk shows its ID and IP address.
- Sound is off by default. Set `MUTED="false"` there to switch it on.
- Replace the placeholder `!LOCKED!` in `installer/preseed.cfg` with a real SHA-512 hash (`mkpasswd -m sha-512`).

The installed system uses English, a US keyboard and the time zone Europe/Berlin. Change them in `installer/preseed.cfg` if needed.

For many devices, `./installer/build-iso.sh --unattended <Debian ISO>` builds an ISO that installs without a question. **It erases the first built-in disk of every PC that starts from it**, so its name says so and it is not part of the releases.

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

#### Backup and password

"Account", "Download backup" returns one file with all devices, names and credentials, so keep it safe. To restore it, stop the server and put the file into the volume as `flk.db`:
```bash
docker compose stop
docker compose run --rm --no-deps -v "$PWD/flk-2026-12-26.db:/backup.db:ro" flk sh -c 'cat /backup.db > /data/flk.db'
docker compose start
```

If you have forgotten the password, these commands let you set a new one. The devices stay connected to the server:
```bash
docker compose exec flk python -c 'import sqlite3; d = sqlite3.connect("/data/flk.db"); d.execute("DELETE FROM meta WHERE key = \'password\'"); d.execute("DELETE FROM session"); d.commit()'
docker compose restart
```

#### How devices connect

Both sides prove with SPAKE2 that they know the code, without revealing it. An attacker in between gets one guess per attempt, and five wrong attempts end the code. Then the device receives its own password and the certificate authority of the server, and accepts nothing else from then on. Every device can only read and write its own topics.

Pictures of the screens are taken only while somebody has the website open, at most 960 pixels wide. Only the latest one per device is kept, and only in memory. A picture shows everything on the screen, including what a visitor is typing.

#### API

All paths are listed in `/openapi.json`. The website uses the tenant `default`.
- `PUT /api/v1/tenants/default/devices/<device_id>/config` changes settings, `POST .../cmd` sends a command. Both return an `id`.
- `GET .../acks/<id>` returns the result (for example of `logs`), 404 while there is none. The last 50 per device are kept in memory.
- `GET .../screenshot` returns the picture that the command `screenshot` has taken.
- Settings for a device that is offline are collected until it confirms them.

## Tests
```bash
sudo apt install -y python3-pytest python3-paho-mqtt python3-fastapi python3-httpx python3-uvicorn python3-spake2 python3-cryptography mosquitto shellcheck
sudo apt install -y chromium chromium-driver python3-selenium python3-pil     # for the tests of the website
python3 -m pytest tests
(cd app && cargo test --lib --test agent)
./tests/browser.sh     # with real Chromium, needs Docker
FLK_TEST_SERVER=<directory> cargo test --test agent server     # in app/, with a running tests/server.sh <directory>
```

## Try it in QEMU on Windows
Needs PowerShell 7.3, QEMU for Windows and, for the test server, Docker in WSL Debian:
```powershell
.\tests\vm.ps1 install     # once, needs the ISO from step 1 as flk-installer.iso. Press Enter at the end.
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

## Updates

Every night the device installs Debian's security updates and looks for a new version of FLK at `APP_UPDATE_URL`, which is the latest release of this repository. An empty value switches FLK updates off. `sudo flk ctl update_now` starts everything at once, `update_now app` only FLK.

- A package is only used if its Ed25519 signature matches `/usr/share/flk/update-key.pem` and if it is newer than the installed version.
- A new version has to show a page or the status screen for two minutes. After three failed starts, or if nothing appears within six minutes, the device returns to the previous version and does not try the new one again.
- The same applies to Chromium. Its profile is copied before the update and comes back together with the old version, so logins survive.
- A power cut during an update is safe. The next start finishes the update or takes it back.
- Without a connected display the device cannot tell whether a new Chromium works. It waits until there is one.
- The management website shows an update that was taken back on the "Device" tab.

### Making a release

The first time, create the key pair on your own computer. The private key becomes the secret `FLK_SIGNING_KEY` of the environment `release` on GitHub. Keep a copy in a safe place, because devices accept no other key.
```bash
openssl genpkey -algorithm ed25519 -out flk-signing-key.pem
openssl pkey -in flk-signing-key.pem -pubout -out rootfs/usr/share/flk/update-key.pem
gh secret set FLK_SIGNING_KEY --env release < flk-signing-key.pem
```
Then, for every release, raise the version in `app/Cargo.toml`, commit it and push a tag with the same number, such as `v0.5.0`. GitHub runs the tests, builds the program and the ISO, signs the package and publishes the release.

## Settings screen

Press Ctrl+Alt+S, or hold the top left corner of a touchscreen for 5 seconds. A device without a page opens it without a PIN and asks for a new one, so you can set it up without a server. Once a page is running, a PIN is required:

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

`sudo flk ctl history` shows the event log: every start of the device with its reason, restarts of the browser and crashed pages. `NO SHUTDOWN` means that the power went out, or that the device crashed or hung. The log is in `/data/state/events.log`, survives restarts and takes up 256 KB at most. The journal (`logs`) is only in RAM and empty after every restart.

`flk ctl set` changes the same settings as the `config` topic, all other words are commands as in the `cmd` topic.

## MQTT topics

- `flk/<tenant>/<device_id>/state` *(retained, LWT)*: status, IP, MAC, temperature, CPU/RAM, read-only state, display and its modes, sound, page and browser, last update
- `flk/<tenant>/<device_id>/config` *(retained)*: `player_url`, `resolution`, `rotation`, `display_power` (`on`/`off`/`schedule`), `schedule` (`dark_start`/`dark_end`/`days`), `display_off_method` (`auto`/`signal`/`cec`/`black`), `display_ddc`, `volume`, `muted`, `audio_output` (`auto`/`hdmi`/`analog`), `local_volume_keys`, `osk` (`auto`/`on`/`off`), `osk_layout` (`en`/`de`), `language` (`en`/`de`), `cookie_banner` (`off`/`reject`/`accept`), `save_passwords`, `av1`, `engine`, and `mode` for Cog
- `flk/<tenant>/<device_id>/cmd`: `set_volume` (`value`), `volume_up`, `volume_down` (`step`), `mute`, `unmute`, `display_on`, `display_off`, `reload`, `restart_browser`, `identify` (`seconds`), `set_pin` (`pin`), `screenshot`, `update_now`, `logs`, `history`, `ping`, `reboot`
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

- `reject` declines everything that is not necessary. This is usually enough.
- `accept` agrees to everything. It is needed only if parts of the page are missing otherwise, such as maps or embedded videos. The operator of the device agrees here, not the visitor in front of it.
- A banner that is not recognized stays on screen. Answer it once with a mouse or keyboard, the page then remembers it.
- If a page loads again after every answer and keeps asking, the device leaves it alone for ten minutes.
- Changing the setting restarts the browser.

`app/cookies/update.sh <version>` brings newer rules from [autoconsent](https://github.com/duckduckgo/autoconsent).

## Contributing

Report bugs and ideas as [issues](https://github.com/RayTrunk/FerrumLinuxKiosk/issues). Before you send a change, run the tests above.

## Directory layout

```text
ferrum-linux-kiosk/
├── assets/
│   └── flk-boot-logo.svg             # 16:9 vector boot logo (FLK)
├── installer/
│   ├── preseed.cfg                   # Answers for the Debian installer behind the screens
│   ├── grub.cfg, theme/              # Start menu of the USB stick
│   ├── initrd/                       # Additions to the Debian installer
│   ├── build-iso.sh                  # Builds the USB installer (BIOS and UEFI)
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
│       ├── flk/fallback/index.html   # Fallback screen for Cog
│       └── plymouth/themes/flk/      # Silent boot splash theme
├── app/                              # Rust: browser session, status screen, agent and flk ctl
├── server/
│   ├── Dockerfile, docker-compose.yml
│   └── api/                          # Website, REST API, and the MQTT broker it runs
├── tests/                            # pytest: API, shell scripts; QEMU test scripts
└── docs/
    └── VERIFICATION.md               # Hardware acceptance & BIOS checklist
```

## License

Copyright (C) 2026 RayTrunk

FLK, including the management server, is free software under the [GNU Affero General Public License v3.0](LICENSE) (`AGPL-3.0-only`). It comes without any warranty. If you run a modified version of the server for others over a network, you have to offer them its source code.

Debian and the packages installed with FLK keep their own licenses. The font B612 in `app/assets` is licensed under the SIL Open Font License, see `app/assets/B612-LICENSE.txt`. `app/cookies/consent.js` and `app/cookies/rules.txt` contain autoconsent by DuckDuckGo under the Mozilla Public License 2.0, see `app/cookies/LICENSE-autoconsent.txt`.
