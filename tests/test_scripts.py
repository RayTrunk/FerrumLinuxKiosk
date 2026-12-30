import datetime as dt
import os
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
SBIN = ROOT / "rootfs/usr/local/sbin"
SCRIPTS = sorted(SBIN.iterdir()) + sorted((ROOT / "installer").glob("*.sh"))


@pytest.fixture
def fake(tmp_path):
    """Puts recording stand-ins for system commands first in PATH."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()

    class Env:
        log = tmp_path / "calls"

        def command(self, name, body="exit 0"):
            path = bin_dir / name
            path.write_text(f'#!/bin/bash\necho "{name} $*" >> "{self.log}"\n{body}\n')
            path.chmod(0o755)

        def run(self, script, **env):
            path = f"{bin_dir}:{os.environ['PATH']}"
            return subprocess.run(
                ["bash", str(SBIN / script)],
                env={**os.environ, "PATH": path, **env},
                capture_output=True,
                text=True,
            )

        def calls(self):
            return self.log.read_text().splitlines() if self.log.exists() else []

    return Env()


@pytest.fixture
def kiosk(fake, tmp_path):
    output = tmp_path / "drm/card1-HDMI-A-1"
    output.mkdir(parents=True)
    (output / "status").write_text("connected\n")
    (output / "modes").write_text("3840x2160\n1920x1080\n")
    fake.command("curl")
    fake.command("cog", 'echo "video_mode=${COG_PLATFORM_DRM_VIDEO_MODE:-}"')
    fake.command("weston")

    def start(**conf):
        path = tmp_path / "flk.conf"
        values = {"PLAYER_URL": "https://p.example/", **conf}
        path.write_text("".join(f"{k}='{v}'\n" for k, v in values.items()))
        res = fake.run(
            "flk-kiosk-start", FLK_CONF=str(path), FLK_DRM_DIR=str(tmp_path / "drm"), XDG_RUNTIME_DIR=str(tmp_path)
        )
        assert res.returncode == 0, res.stderr
        return res.stdout, fake.calls()[-1]

    return start


def test_chromium_runs_on_sway(kiosk, fake, tmp_path, monkeypatch):
    fake.command("sway", 'echo "options=${XKB_DEFAULT_OPTIONS}"')
    monkeypatch.setenv("FLK_BIN", "/bin/true")
    out, call = kiosk()
    assert call == "sway --config /usr/share/flk/sway.conf"
    assert "options=srvrkeys:none" in out
    _, call = kiosk(ENGINE="cog")
    assert call.startswith("cog ")


# Cog counts counter-clockwise quarter turns, DISPLAY_ROTATION is clockwise degrees.
@pytest.mark.parametrize("degrees, turns", [("90", 3), ("180", 2), ("270", 1)])
def test_drm_rotation(kiosk, degrees, turns):
    _, cog = kiosk(DISPLAY_ROTATION=degrees)
    assert f"--platform-params=renderer=gles,rotation={turns}" in cog


def test_drm_without_rotation(kiosk):
    _, cog = kiosk(DISPLAY_ROTATION="0")
    assert cog == "cog --platform=drm https://p.example/"


@pytest.mark.parametrize("wanted, mode", [("1920x1080@60", "1920x1080"), ("1280x720", "")])
def test_drm_uses_only_modes_the_display_offers(kiosk, wanted, mode):
    out, _ = kiosk(DISPLAY_RESOLUTION=wanted)
    assert f"video_mode={mode}\n" in out


def test_weston_output_settings(kiosk, tmp_path):
    kiosk(MODE="wayland-osk", DISPLAY_ROTATION="90", DISPLAY_RESOLUTION="1920x1080@60")
    ini = (tmp_path / "weston.ini").read_text()
    assert "[output]\nname=HDMI-A-1\nmode=1920x1080@60\ntransform=rotate-90\n" in ini


@pytest.fixture
def maintenance(fake, tmp_path):
    run_dir = tmp_path / "run"
    run_dir.mkdir()
    (tmp_path / "last-update.txt").write_text("old\n")
    status = tmp_path / "dpkg-status"
    status.write_text("v1\n")
    fake.command("flk-root-exec", 'exec "$@"')
    fake.command("apt-get")
    fake.command("unattended-upgrade")
    fake.command("systemctl")
    fake.command("flk")
    fake.command("flk-browser")

    def run(daily_reboot, window=("", ""), **env):
        conf = tmp_path / "flk.conf"
        start, end = window
        conf.write_text(f"DAILY_REBOOT={daily_reboot}\nUPDATE_WINDOW_START={start}\nUPDATE_WINDOW_END={end}\n")
        res = fake.run(
            "flk-maintenance-update",
            FLK_CONF=str(conf),
            FLK_RUN_DIR=str(run_dir),
            FLK_STATE_DIR=str(tmp_path),
            FLK_DPKG_STATUS=str(status),
            **env,
        )
        return res.returncode, (tmp_path / "last-update.txt").read_text() != "old\n", "systemctl reboot" in fake.calls()

    run.fake, run.status = fake, status
    return run


def test_successful_update_is_recorded(maintenance):
    assert maintenance("false") == (0, True, False)
    assert any(call.startswith("apt-get") and call.endswith("update") for call in maintenance.fake.calls())


@pytest.mark.parametrize("broken", ["apt-get", "unattended-upgrade", "flk-root-exec"])
def test_failed_update_is_not_recorded(maintenance, broken):
    maintenance.fake.command(broken, "exit 1")
    assert maintenance("false") == (1, False, False)


def test_daily_reboot_also_follows_a_failed_update(maintenance):
    maintenance.fake.command("apt-get", "exit 1")
    assert maintenance("true") == (1, False, True)


def test_the_agent_learns_why_the_device_restarts(maintenance, tmp_path):
    (tmp_path / "run/flk").mkdir()
    assert maintenance("true") == (0, True, True)
    assert (tmp_path / "run/flk/restart-reason").read_text() == "nightly maintenance\n"


def test_changed_packages_force_a_reboot(maintenance):
    maintenance.fake.command("unattended-upgrade", f'echo v2 > "{maintenance.status}"')
    assert maintenance("false") == (0, True, True)


def around_now(start, end):
    now = dt.datetime.now()
    return tuple((now + dt.timedelta(hours=h)).strftime("%H:%M") for h in (start, end))


# A clock that is corrected after a power cut makes the timer catch up at any time of the day.
def test_the_timer_only_updates_in_the_window(maintenance):
    timer = {"TRIGGER_UNIT": "flk-maintenance.timer"}
    assert maintenance("true", around_now(2, 3), **timer) == (0, False, False)
    assert maintenance.fake.calls() == []
    assert maintenance("true", around_now(-1, 1), **timer) == (0, True, True)


def test_a_requested_update_ignores_the_window(maintenance):
    assert maintenance("true", around_now(2, 3)) == (0, True, True)


def test_the_window_may_span_midnight_or_be_missing(maintenance):
    timer = {"TRIGGER_UNIT": "flk-maintenance.timer"}
    assert maintenance("false", around_now(3, 2), **timer) == (0, True, False)
    (maintenance.status.parent / "last-update.txt").write_text("old\n")
    assert maintenance("false", ("soon", ""), **timer)[0] == 0


@pytest.mark.parametrize("script", SCRIPTS, ids=lambda p: p.name)
def test_shellcheck(script):
    res = subprocess.run(["shellcheck", "-S", "warning", str(script)], capture_output=True, text=True)
    assert res.returncode == 0, res.stdout
