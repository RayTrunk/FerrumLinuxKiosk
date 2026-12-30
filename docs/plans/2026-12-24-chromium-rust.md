# FLK rebuild: Chromium and one Rust binary

Status: approved by the owner on 2026-12-24. All phases are built. Still open are an installation with the new screens on real hardware, the checks with a real touchscreen and the 7-day test.

## 1. Why

Cog (WPE WebKit) refuses to start videos with sound unless somebody touches the screen, and it has no option to change that. An unattended kiosk is therefore always silent. The display cannot be switched off on monitors without DDC/CI, and the agent then retries forever. Browser, agent and shell scripts are also spread over many files that can only be updated together.

Measured on the test device (Intel J4125, 1080p60 monitor, one run each):

| | Cog | Chromium 156 | Chromium, AV1 hidden |
|---|---|---|---|
| Video starts with sound | no | yes | yes |
| 60 fps clip: late frames in 10 s | 5 | 0 | 0 |
| YouTube 24 fps: irregular frames in 14 s | 2 | 30 | 0 |
| YouTube: total CPU | 9 % | 33 % | 8 % |
| Browser memory (PSS) | 511 MB | 824 MB | 711 MB |

### Goals
- Video and sound start without anybody touching the device.
- Everything listed in section 5 can be controlled remotely, on the device itself and with a local command.
- Logins survive reboots, power cuts and updates.
- Browser and FLK app update independently, and a broken update undoes itself.
- The screen never shows a browser error page, a dinosaur or a desktop.

### Not part of this rebuild
- Web interface for the server, several displays per device, ARM devices, Wi-Fi setup on the screen.
- Returning to the start page after inactivity, volume schedules. Both fit in later without changing the design.
- Cutting the monitor's power. FLK can only send it to standby or show black.
- 24 fps video on a 60 Hz monitor keeps its slight judder. No browser can fix that.

## 2. Approaches considered

| Approach | Decision |
|---|---|
| **Debian's Chromium, controlled by a Rust binary** | **Chosen.** Security updates come from Debian, H.264 and VA-API are included. |
| CEF inside a Rust binary | Rejected. We would have to build Chromium with codecs ourselves and ship every security update. |
| Keep Cog and patch it | Rejected. We would maintain our own browser build just for sound. |

`sway` replaces Weston as the compositor. It was tested on the device: display off/on, rotation and a change to 50 Hz work while Chromium keeps running, and all 480 frames in 8 s of a 60 fps clip were on time. Weston offers no control interface for this.

## 3. Structure

One binary, `flk`, with subcommands. It runs as two processes, so that the part next to the browser has no root rights.

```text
flk-agent.service (root)                 flk-kiosk.service (user kiosk)
  flk agent                                sway
   |- MQTT, config, schedule                 \- flk session
   |- telemetry, reboot, updates                 |- starts Chromium, controls it over a pipe
   \- /run/flk/agent.sock <----------------------|- display (sway), sound (PipeWire)
            ^                                    \- status screen, settings screen, keyboard
            \-- flk ctl (root)
```

| Command | Task | Replaces |
|---|---|---|
| `flk agent` | MQTT, config, schedule, telemetry, updates, systemd watchdog | Python agent |
| `flk session` | browser, display, sound, status screen, settings screen, keyboard | `flk-kiosk-start`, `flk-display-ctl`, fallback page |
| `flk ctl …` | local control, root only | none |

These shell scripts stay: `flk-identity`, `flk-maintenance-update`, `flk-ro-setup`, `flk-root-exec`, `flk-rescue-check`. They work and are tested. The rescue script additionally clears the Chromium profile.

Rules:
- Chromium is controlled with `--remote-debugging-pipe`. **No network port is opened.**
- The agent owns the socket and checks the user ID of every client: user `kiosk` may only act as the session, only root may send commands.
- If the agent is not running, the session keeps showing the page with the settings from `flk.conf`.
- Only fixed programs with fixed arguments are started, never a shell with text from the network.
- The binary is linked statically (`x86_64-unknown-linux-musl`), so Debian updates cannot break it.
- Main libraries: `tokio`, `serde`, `rumqttc` with `rustls`, `ed25519-dalek`, `image`. Licenses are checked in CI (AGPL-3.0-only compatible).

## 4. Behavior

### 4.1 What the screen shows

| Situation | Screen |
|---|---|
| `PLAYER_URL` empty or still the placeholder | status screen, "No page configured", with a way into the settings |
| Page is being opened for the first time | status screen, "Connecting" |
| Page unreachable (DNS, connection, certificate, HTTP 5xx) | status screen, "Page not reachable", host name, next attempt |
| No network | status screen, "No network connection" |
| Connection lost while the page is running | **page stays**, so that players with an offline cache keep playing |
| An embedded frame fails | that frame stays black, the rest of the page keeps running |
| HTTP 4xx | page as delivered by the server |

```text
+--------------------------------------------------+
|                                                  |
|                    [FLK logo]                    |
|                                                  |
|                    FLK-A1B2C3                    |
|                                                  |
|               LAN    192.168.1.50                |
|               Wi-Fi  not connected               |
|                                                  |
|               No page configured                 |
|                                                  |
|                                                  |
+--------------------------------------------------+
```

- The ID is the FLK device ID (`FLK-` and the last 6 digits of the MAC address), the same one used for remote management.
- IPv4 addresses of all connected interfaces are listed and update by themselves. If an interface has none, its global IPv6 address is shown.
- Only the host name of the page appears, never the full address, because it may contain access tokens.
- Language is English by default. German can be selected.
- The next attempts follow after 2, 5, 10, 30 and then every 60 s, and immediately when the network returns.

**No dinosaur:** `flk session` intercepts failed page requests before Chromium draws its error page, and delivers the status screen instead. Tested on the device with a refused connection and an unknown host. The Chromium policy `AllowDinosaurEasterEgg=false` is set as well. Certificate errors take a different path inside Chromium and must be proven in phase 1.

### 4.2 Browser
- Full screen, sound without a gesture, no first-run pages, translation or crash dialogs.
- **Logins are kept.** The profile with cookies, local storage and saved passwords is in `/data/kiosk/chromium` on the writable partition. Session cookies are restored as well. Chromium writes some data with a delay, so a power cut can lose the last seconds before it, but not older logins.
- Saving passwords can be switched off (`SAVE_PASSWORDS`). An unattended device has nobody to unlock a keyring, so saved logins are practically unprotected against somebody who removes the disk. Devices in public places should not hold personal accounts.
- Policies block downloads, extensions, `chrome://`, `file://`, developer tools for users, printing, and access to camera, microphone and location.
- New windows are closed and their address opens in the existing window.
- If the page crashes, it reloads after 1 s. After 3 crashes in 5 minutes, or if it does not respond for 90 s, the browser restarts.
- Hidden AV1: with `AV1="auto"`, FLK asks VA-API whether the GPU decodes AV1. If not, pages are told that AV1 is unsupported, so that they can deliver VP9 or H.264.
- Keyboard shortcuts for closing windows, switching consoles and leaving full screen have no effect.

### 4.3 Sound
- Volume 0 to 100 % and mute are separate. Unmuting restores the previous volume.
- Output `auto` uses HDMI if the monitor reports sound, otherwise the analog output. A fixed output can be set.
- FLK controls the system volume through PipeWire. It applies to every page, including embedded videos.
- While the display is off, sound is muted. Afterwards the previous state returns.
- Volume keys on an attached keyboard work only with `LOCAL_VOLUME_KEYS="true"`, so that visitors cannot silence a sign.

### 4.4 Display
- "Off" switches off the HDMI/DP signal, so that the monitor can go to standby by itself. This needs no DDC/CI.
- `display_off_method` selects how the display goes dark:

| Value | Effect | Needs |
|---|---|---|
| `auto` (default) | `cec` if an adapter is found, and always `signal` | none |
| `signal` | HDMI/DP signal off, monitor goes to standby by itself | none |
| `cec` | standby and wake-up command to a TV | CEC adapter |
| `black` | black picture, page and signal keep running, backlight stays on | none |

- CEC: Intel's HDMI ports normally do not offer it, and the test device has none. Debian's kernel supports DisplayPort-to-HDMI adapters that pass CEC through, and USB adapters from Pulse-Eight. FLK uses whatever appears as `/dev/cec*`.
- All methods follow the same schedule with start, end and weekdays.
- DDC/CI is optional (`DISPLAY_DDC="true"`). If the monitor does not answer the first attempt, FLK does not ask again until the next start.
- Resolution, refresh rate and rotation change without restarting the browser. If the monitor does not offer the mode, the current one stays and the acknowledgement contains an error.
- The selectable resolutions come from the monitor itself. On the settings screen a new resolution or rotation returns to the old one after 15 s unless it is confirmed.
- If no monitor is connected, everything keeps running and the picture appears once one is plugged in.

### 4.5 On-screen keyboard (OSK)
- It can be switched on and off in the settings: `on` always, `off` never, `auto` (default) only if a touchscreen is present.
- It opens when a text field gets the focus, and closes on the hide key or when the focus is lost.
- Layouts English (default) and German with umlauts, ß and €. Number, phone, email and web address fields get a suitable layout.
- It appears in the half of the screen that was not touched, so that it does not cover the field.
- FLK draws the keyboard itself, on a layer of the compositor above the browser. Inside the page it would be dead as soon as the page opens a modal dialog, such as a login. Pages can neither see nor cover it. It also works in embedded pages of other hosts.
- It disappears after 60 s without a key, because a visitor who leaves does not close it.
- Input is never logged. Password fields show no key preview.

### 4.6 Settings screen on the device
- Opens with Ctrl+Alt+S on a keyboard, or by holding the top left corner for 5 s on a touchscreen. FLK reads the touchscreen itself for this, because the browser takes a long touch away from the page.
- It is a window of its own in front of the page.
- Protected by a PIN. During the first setup, while no page is configured, it opens without one and asks for a new PIN. Without a PIN it cannot be opened once a page is running. The server and `flk ctl` can set a new PIN at any time.
- The agent checks the PIN, not the browser session, and accepts changes from the session only after that. After 5 wrong PINs it is locked for 5 minutes. Only a salted hash of the PIN is stored.
- Shows and changes: page address, sound on/off and volume, output, on-screen keyboard, display schedule and method, rotation, resolution, language of the keyboard. Also shows ID, IP addresses and versions, and offers reload, update and restart.
- The running page stays loaded behind it. It cannot read or operate the settings screen.
- It closes after 2 minutes without input.
- The copyright line "(C) R. Trunk" appears only here, not on the status screen.
- Changes made here and on the server use the same settings, the last change wins. The device reports its values. A `config` that the broker merely resends does not overwrite a local change.

### 4.7 Design of all FLK screens
- Follows Apple's Human Interface Guidelines for hierarchy, spacing, contrast, clear wording, touch targets of at least 44 pt and reduced motion.
- **No rounded corners anywhere**: logo areas, fields, buttons, switches, keys.
- Apple's own fonts and symbols may not be shipped. FLK uses a free font from Debian.
- The design plugin is used, and mock-ups of the status screen, settings screen and keyboard are approved before they are built.

## 5. What can be controlled

All of this is available through the server (MQTT/API), locally with `flk ctl` and, for the items in 4.6, on the settings screen.

### 5.1 Permanent settings (`config`)

| Field | Values | Default | Key in `flk.conf` | New |
|---|---|---|---|---|
| `player_url` | http(s) address or empty | empty | `PLAYER_URL` | empty allowed |
| `engine` | `chromium`, `cog` | `chromium` | `ENGINE` | yes |
| `resolution` | `auto`, `1920x1080`, `1920x1080@50` | `auto` | `DISPLAY_RESOLUTION` | refresh rate always effective |
| `rotation` | 0, 90, 180, 270 | 0 | `DISPLAY_ROTATION` | none |
| `display_power` | `on`, `off`, `schedule` | `on` | `DISPLAY_POWER` | none |
| `schedule` | `dark_start`, `dark_end`, `days` | 22:00 to 06:00 | `DARK_START`, `DARK_END` | none |
| `display_off_method` | `auto`, `signal`, `cec`, `black` | `auto` | `DISPLAY_OFF_METHOD` | yes |
| `display_ddc` | true, false | false | `DISPLAY_DDC` | yes |
| `volume` | 0 to 100 | 40 | `VOLUME` | yes |
| `muted` | true, false | **true** (sound off) | `MUTED` | yes |
| `audio_output` | `auto`, `hdmi`, `analog` | `auto` | `AUDIO_OUTPUT` | yes |
| `local_volume_keys` | true, false | false | `LOCAL_VOLUME_KEYS` | yes |
| `osk` | `auto`, `on`, `off` | `auto` | `OSK` | yes |
| `osk_layout` | `en`, `de` | `en` | `OSK_LAYOUT` | yes |
| `language` | `en`, `de` | `en` | `UI_LANGUAGE` | yes |
| `cookie_banner` | `off`, `reject`, `accept` | `off` | `COOKIE_BANNER` | yes |
| `save_passwords` | true, false | true | `SAVE_PASSWORDS` | yes |
| `av1` | `auto`, `on`, `off` | `auto` | `AV1` | yes |

`flk.conf` keeps its format. Existing files stay valid, missing keys get the default. `mode` is still accepted: `wayland-osk` becomes `osk=on`, `drm` changes nothing. `debug_inspector` is dropped, because it would open a network port. It is accepted, ignored and reported.

### 5.2 Immediate commands (`cmd`)

| Command | Parameter | Effect |
|---|---|---|
| `set_volume` | `value` 0 to 100 | sets the volume |
| `volume_up`, `volume_down` | `step`, default 5 | changes the volume |
| `mute`, `unmute` | none | switches sound off or on |
| `display_on`, `display_off` | none | switches the display |
| `reload` | none | reloads the page (previously restarted the service) |
| `restart_browser` | none | restarts Chromium |
| `screenshot` | none | picture of the screen, JPEG, at most 960 px wide and 512 KB |
| `identify` | `seconds`, default 30 | shows the device ID and IP over the running page |
| `set_pin` | `pin` 4 to 8 digits | sets the PIN for the settings screen |
| `update_now` | `scope`: `system` (default), `browser`, `app` | starts an update |
| `logs`, `ping`, `reboot` | none | unchanged |

**Precedence:** a command applies until the matching setting changes, the schedule switches (display only) or the device restarts. This is how `display_on` and `display_off` already work today. An unchanged `config` resent by the broker does not end a command.

Every command gets an acknowledgement with `id`, `ok` and `detail`. Values outside the range are rejected, not adjusted.

### 5.3 Additional status fields

`engine`, `browser_version`, `app_version`, `page_state` (`none`, `connecting`, `ok`, `unreachable`), `page_error`, `volume`, `muted`, `audio_output`, `refresh_hz`, `display_name`, `display_modes`, `display_off_method`, `cec_present`, `settings_pin_set`, `touch_present`, `osk_visible`, `last_browser_update`, `last_app_update`, `last_rollback`. All existing fields stay.

### 5.4 Changes on the server
- `DeviceConfig` and `DeviceCommand` get the fields and commands above with the same limits.
- New: `GET .../devices/{id}/screenshot` returns the latest picture. Only one per device is kept in memory.
- The PIN is sent as a command and not as a retained setting, so that it does not stay on the broker.
- Topics and access rules stay the same. Old devices keep working and report new commands as unknown.
- The server stays Python in this rebuild.

## 6. Updates

The root filesystem **stays read-only**. It is only writable for the moment in which an update is installed, as today. Changes otherwise go to RAM and are gone after a reboot. Only `/data` is permanently writable: settings, logins, app versions.

| Part | Source | Location | Trigger |
|---|---|---|---|
| System | Debian security updates | root filesystem | nightly, `update_now` |
| Browser | Debian security updates | root filesystem | nightly, `update_now` with `browser` |
| FLK app | signed package from GitHub Releases | `/data/flk/app/<version>/` | nightly, `update_now` with `app` |

**App**
1. The device loads a small manifest over HTTPS and checks its Ed25519 signature against the public key in the read-only root filesystem. The manifest names the version, size and SHA-256 of the package. Versions that are not newer, or that did not work on this device, are refused.
2. The package is unpacked to its own folder. The link `current` moves to it, `previous` keeps the old one, and both services restart.
3. The version counts as good after 120 s with a displayed page or status screen. "Page not reachable" is no reason for a rollback. Without a display only the app is judged, not the browser.
4. After 3 failed starts, or after 6 minutes without success, `previous` returns. The version is blocked and reported in `last_rollback`.
5. The version from the installation stays in `/usr/lib/flk/` as the last resort. The start script `flk` selects the version, and the shell script `flk-app` switches it, so that this still works if a new binary does not start at all.

`APP_UPDATE_URL` points to the latest GitHub release and can be changed for own servers. Empty means no app updates.

Releases are built and signed by GitHub Actions from a version tag, together with an ISO. They are never created automatically from every commit. The private signing key never belongs on a device or in the repository.

**Browser**
- The packages of the running and the previous version are kept in `/data/flk/debs/`. If Chromium shows nothing within 6 minutes after an update and reboot, FLK reinstalls the previous version once, blocks the new one and reports it.
- An older Chromium may not accept a profile that a newer one has changed. FLK therefore copies the profile (without caches) before the new browser starts for the first time and restores this copy together with the old version, so that logins survive a rollback.
- App and browser never change in the same night, otherwise it would not be clear which one to take back.
- Changes to the root filesystem need a reboot, as today. The nightly run stays at 03:00 plus up to 25 minutes.

**New functions later**

New functions normally arrive with an app update, without a new installation. If one also needs changes to the system, the signed package contains a system part: unit files, policies, scripts and a list of additional Debian packages. The agent installs it through `flk-root-exec` and reboots. A rollback also restores the previous system part. Additional Debian packages stay installed.

## 7. Implementation

Each phase is its own branch and is merged only after its checks pass on the test device. Tests are written before the code.

| Phase | Content | Done when |
|---|---|---|
| **1. Browser** | mock-ups, `flk session`, sway, Chromium, status screen, error handling, logins, AV1, policies | No error page appears for DNS errors, refused connections, certificate errors, HTTP 500 and unplugged cable. Video with sound starts after a cold boot without input. A login survives a reboot, a power cut and a browser update. No open port. |
| **2. Control** | `flk agent` replaces Python, sound, display, schedule, telemetry, `flk ctl` | Everything in 5.1 and 5.2 works except keyboard, PIN, screenshot and app update. The monitor goes to standby and wakes up, black picture works, CEC if an adapter is available. The current server controls the new agent. |
| **3. Local operation** | OSK with both layouts, settings screen with PIN | A new device can be set up completely without a server. The page cannot reach the settings screen. Keyboard input works in normal pages, embedded pages and full-screen elements, and on pages with a strict Content Security Policy. Checked on a real touchscreen. |
| **4. Server** | API fields, commands, screenshot on both sides | Tests for limits and for old devices pass. |
| **4b. Website** | management website, one container, connecting devices with a code | Every control works in a real browser. The test device connects with a code and is controlled from the website. Devices are isolated, wrong codes and passwords are limited. |
| **5. Updates** | GitHub releases, app packages with system part, signature, rollback, browser rollback with profile copy | A wrong signature is rejected. A deliberately broken version and a power cut during the update both end in a working device. |
| **6. Delivery** | `install.sh`, ISO with the approved screens below, README, checklist | Fresh installation with UEFI and BIOS works, an existing device can be converted with `install.sh` without losing its config. |

### Management website (approved on 2026-12-26)

For people who host the server themselves: one account, one container, no tenants visible. The overview is a wall with the screens of all devices, upright ones stay upright. The topics keep the tenant, so that a hosted version stays possible.

Pictures of the finished website: [overview](../images/overview.png), [device](../images/device.png), [phone](../images/phone.png)

### Installer screens (approved on 2026-12-26)

The installer appears as Ferrum Linux Kiosk from the first picture on and does not mention Debian. "Based on Debian 13" stands in the README and on the settings screen, and the licenses stay complete. The internal system name (`/etc/os-release`) stays Debian, because updates depend on it.

| Screen | Behavior |
|---|---|
| [Start menu](installer/inst-1-start.png) | Starts from the disk after 30 s. A forgotten USB stick deletes nothing. |
| [Confirmation](installer/inst-2-disk.png) | Names the disk and what is on it. "Cancel" is selected. |
| [Installation](installer/inst-3-run.png) | One progress bar with five steps. |
| [Finished](installer/inst-4-done.png) | Device ID and address, restarts when the stick is removed. |
| [Error](installer/inst-5-error.png) | Says what is missing and what to do. |

- The start menu is a GRUB theme. The other screens are drawn by `flk` while the Debian installer works unseen. *Proven in QEMU with UEFI and BIOS. The start menu is written before the kiosk is set up, so these two steps changed places.*
- An ISO without the question, for many devices, is a separate file with a clear name.
- GRUB, the boot entry and the text console of the installed device also say Ferrum Linux Kiosk.

Then the test device runs for 7 days. Target: no manual intervention, no browser crash loop, browser memory stable after the first day. Only then is Cog removed, in a separate change. Until then `ENGINE="cog"` switches back, without status screen, keyboard and live display changes.

### Checks to do first in phase 1
These could change details, but not the design:
1. Certificate errors: does the status screen appear without a visible flash? *Yes. Chromium reports them as a general failure, so the screen says "no secure connection".*
2. Does the policy against developer tools leave control over the pipe intact? If not, the shortcuts are blocked in sway. *It does not, so sway blocks them.*
3. Does sway's direction of rotation match the current meaning of `rotation`?
4. Does Google accept a login in this controlled browser? Google blocks browsers that it considers automated.

### Automated tests
- Rust unit tests: config, schedule, limits, precedence, retry times, version selection.
- Integration tests with real headless Chromium in a Debian 13 container: error pages, frames, keyboard, crash.
- The existing Python tests for agent behavior serve as the template and are ported before the Python agent is removed.
- `cargo fmt`, `clippy` and `shellcheck` without warnings.

## 8. Requirements and risks

| Risk | Handling |
|---|---|
| Chromium needs more memory than Cog | 4 GB RAM recommended. Devices with 2 GB are not supported until measured. |
| A Chromium update changes the control interface | Health check and rollback from section 6, integration tests against the current Debian version |
| Pairing in the web player is lost when changing from Cog to Chromium | The two browsers store logins differently and cannot be converted. Existing devices must be paired **once**. After that the pairing is kept, see 4.2. |
| Sound suddenly plays | Sound is off by default and must be switched on. |
| Monitor stays awake without a signal | `DISPLAY_DDC` as a second way |

## 9. Decisions

Confirmed by the owner on 2026-12-24: device ID on the status screen, running page stays when the connection drops, sound off by default, 4 GB RAM, on-screen keyboard switchable, dark period by signal, CEC or black picture, rotation and resolution selectable, permanent logins, system updates from Debian and app updates from GitHub, design rules in 4.7, copyright line only on the settings screen.

Made in this plan and approved with it:
1. `sway` instead of Weston, own keyboard. Its default was German at first and is English since 2026-12-26.
2. Settings screen directly on the device, protected by a PIN.
3. Volume 40 % once sound is switched on, volume keys on attached keyboards off.
4. `reload` only reloads the page, `restart_browser` is the hard way.
5. The server remains Python for now.

Decided on 2026-12-27: the project is public under the AGPL-3.0. Its releases can deliver the app packages in phase 5.
