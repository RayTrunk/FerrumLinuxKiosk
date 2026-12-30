# Hardware and acceptance checklist

## BIOS / UEFI settings (before rollout)
- [ ] **Restore on AC Power Loss:** `Power On`
- [ ] **Boot order:** SSD first (USB only for installation/rescue)
- [ ] **Wake on LAN / hardware watchdog:** enabled (if the BIOS offers it)
- [ ] **BIOS password** set

## First start
- [ ] The USB stick shows the start menu and goes on with the disk after 30 seconds
- [ ] The question names the right disk, "Cancel" leaves it unchanged
- [ ] After "Erase and install" the installation finishes without further input, and removing the stick restarts the device
- [ ] A cable that is pulled out during the download only pauses the installation
- [ ] Plymouth shows the FLK logo without scrolling text
- [ ] Hostname is `FLK-<last 6 hex digits of the primary MAC>` (`cat /data/identity.json`)
- [ ] `/` is a read-only overlay (`flk-ro-setup --status` reports `overlay-ro: active`)
- [ ] `/data` is writable; `/home/kiosk` is bound to `/data/kiosk`

## Player, video & on-screen keyboard
- [ ] The page from `PLAYER_URL` starts automatically in full screen
- [ ] Hardware decoding is active (low CPU load with 1080p video)
- [ ] HDMI audio works (if used): `flk ctl unmute`, `flk ctl set_volume 60`
- [ ] A TV that is switched on later stays silent while the kiosk is muted
- [ ] On a real touchscreen, the keyboard opens for a text field, types `Grüße ÄÖß€`, and stays clear of the field
- [ ] The keyboard also works in a login dialog and in an embedded page
- [ ] Touches hit the right place with every rotation
- [ ] Holding the top left corner for 5 seconds opens the settings screen, which asks for the PIN
- [ ] A new device can be set up completely on the settings screen, without a server
- [ ] With the network cable unplugged, the running page stays, and after a restart the status screen says "No network connection"

## Display and sound control
- [ ] `flk ctl display_off` sends the monitor to standby, `flk ctl display_on` wakes it up
- [ ] With `display_off_method=black` the picture is black and the monitor stays on
- [ ] With a CEC adapter, the TV goes to standby and comes back to the right input
- [ ] `flk ctl set rotation=90` turns the picture to match a monitor turned clockwise

## Power loss, updates & watchdog
- [ ] The player's pairing survives a **hard power loss** (pull the plug)
- [ ] `flk-maintenance.timer` is active (`systemctl list-timers flk-maintenance.timer`)
- [ ] After a manual `sudo /usr/local/sbin/flk-maintenance-update`, `/` is `ro` again
- [ ] Hardware watchdog is active (`systemctl show -p RuntimeWatchdogUSec`)
- [ ] After 7 days, `flk ctl history` contains only the nightly restarts: no `NO SHUTDOWN`, no `ENDED UNEXPECTEDLY` and no crashed page

## Updates of app and browser
- [ ] `flk ctl update_now app` installs a newer release, and after two minutes `/data/flk/app/trial` is gone
- [ ] A package with a wrong signature is refused
- [ ] A version that does not start is taken back, `last_rollback` names it
- [ ] Pulling the plug during an update ends in a working device
- [ ] After a rollback of Chromium the logins are still there

## Cookie banners
- [ ] With `cookie_banner=reject`, a page with a known banner shows no banner a few seconds after loading
- [ ] With `cookie_banner=accept`, embedded content of that page appears

## Remote management
- [ ] A device connects with address and code, typed on its settings screen, and appears on the website
- [ ] It connects again by itself after a restart of the server and after a restart of the device
- [ ] The picture on the website matches the screen, also with a rotation
- [ ] The dark schedule (`schedule`: `dark_start`/`dark_end`) switches the display off and on correctly **without internet**
- [ ] Emergency reset with a USB stick holding an empty `flk-reclaim.flag` file cleanly resets pairing and certificates

## VM test status (2026-12-23)
Tested in QEMU with Debian 13.7, one VM each with UEFI and BIOS: installation from the USB stick without input, overlay and its fallback, update run without pending packages, remote management through API and broker (with TLS and Docker Compose), rotation in both modes (`drm` with a VirGL GPU).

Still open because it needs real hardware: hardware decoding, HDMI audio, switching the display off through DDC/CI or CEC, hardware watchdog, power loss, USB emergency reset.

In a VM without a GPU, Cog crashes in `drm` mode (`drm_copy_shm_buffer_into_bo`, software rendering).
