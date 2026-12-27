"""Updates of the app and the browser, including power cuts at every point where something is saved."""
import json
import os
import subprocess

import pytest

from test_scripts import SBIN, fake  # noqa: F401

CUT = """n=$(( $(cat "{0}/count" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "{0}/count"
if [[ "$n" == "$(cat "{0}/cut" 2>/dev/null)" ]]; then kill -9 0; fi"""


class Device:
    """Files in a folder instead of a device. The programs only say which version they are."""

    def __init__(self, fake, tmp_path):
        self.fake, self.dir = fake, tmp_path
        self.app = tmp_path / "data/flk/app"
        self.root = tmp_path / "root"
        self.env = {
            "FLK_DATA": str(tmp_path / "data"), "FLK_ROOT": str(self.root), "FLK_TARGET": str(self.root),
            "FLK_RUN_DIR": str(tmp_path / "run"), "FLK_BUILT_IN": str(tmp_path / "built-in"),
            "FLK_CONF": str(tmp_path / "flk.conf"), "FLK_STATE_DIR": str(tmp_path / "data/state"),
            "FLK_DPKG_STATUS": str(tmp_path / "status"), "PATH": f"{tmp_path}/bin:{SBIN}:{os.environ['PATH']}",
        }  # fmt: skip
        for folder in ("run/flk", "data/state", "root/etc/systemd/system", "root/usr/local/sbin"):
            (tmp_path / folder).mkdir(parents=True)
        self.program(tmp_path / "built-in", "0.4.0")
        self.write_root("0.4.0")
        fake.command("systemctl")
        fake.command("apt-get")
        fake.command("dpkg-query", 'echo "install ok installed"')
        fake.command("sync", CUT.format(tmp_path))
        # Like the real one it does not end with the caller's working directory or lock.
        fake.command("flk-root-exec", 'exec "$@"')

    def program(self, path, version, body=""):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f'#!/bin/bash\n[[ "$1" != --version ]] || {{ echo {version}; exit; }}\n{body}\necho "runs {version} $*"\n')
        path.chmod(0o755)

    def write_root(self, version):
        (self.root / "etc/systemd/system/flk-agent.service").write_text(f"unit {version}\n")
        (self.root / "usr/local/sbin/flk-tool").write_text(f"tool {version}\n")
        (self.root / "usr/local/sbin/flk-tool").chmod(0o755)

    def unpack(self, version, system=True):
        self.program(self.app / version / "flk", version)
        if system:
            for file, text in {
                "etc/systemd/system/flk-agent.service": f"unit {version}\n", "usr/local/sbin/flk-tool": f"tool {version}\n",
                "etc/flk/flk.conf": "defaults\n", "etc/new.conf": "new\n", "usr/share/flk/units": "flk-agent.service\nflk-new.timer\n",
            }.items():  # fmt: skip
                path = self.app / version / "system" / file
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)

    def run(self, *command):
        return subprocess.run(command, env={**os.environ, **self.env}, capture_output=True, text=True, start_new_session=True)

    def boot(self):
        """Returns the version that runs after the start of the agent."""
        out = self.run("bash", str(SBIN / "flk"), "agent")
        return out.stdout.split()[1] if out.stdout.startswith("runs") else None

    def files(self):
        return sorted(
            (str(p.relative_to(self.root)), p.read_text(), p.stat().st_mode & 0o777) for p in self.root.rglob("*") if p.is_file()
        )

    def rollback(self):
        path = self.dir / "data/state/last-rollback.json"
        return json.loads(path.read_text()) if path.exists() else None


@pytest.fixture
def device(fake, tmp_path):  # noqa: F811
    return Device(fake, tmp_path)


def test_a_working_version_stays(device):
    device.unpack("0.5.0")
    assert device.run("flk-app", "activate", "0.5.0").returncode == 0
    assert (device.root / "usr/local/sbin/flk-tool").read_text() == "tool 0.5.0\n"
    assert os.access(device.root / "usr/local/sbin/flk-tool", os.X_OK)
    assert not (device.root / "etc/flk/flk.conf").exists(), "the settings of the device stay"
    assert (device.dir / "run/flk-packages-changed").exists(), "changed system files need a reboot"
    assert "systemctl enable flk-agent.service flk-new.timer" in device.fake.calls()
    assert device.boot() == "0.5.0"
    device.run("flk-app", "good")
    assert [device.boot() for _ in range(5)] == ["0.5.0"] * 5
    device.run("flk-app", "check")
    assert device.boot() == "0.5.0" and device.rollback() is None
    assert (device.dir / "data/state/last-app-update.txt").exists()


def test_only_the_last_two_versions_are_kept(device):
    for version in ("0.5.0", "0.6.0", "0.10.0"):
        device.unpack(version, system=False)
        assert device.run("flk-app", "activate", version).returncode == 0
        device.run("flk-app", "good")
    assert sorted(p.name for p in device.app.glob("*.*.*")) == ["0.10.0", "0.6.0"]
    assert not (device.dir / "run/flk-packages-changed").exists(), "without new system files nothing needs a reboot"


def test_a_version_that_ends_at_once_is_given_up(device):
    before = device.files()
    device.unpack("0.5.0")
    device.run("flk-app", "activate", "0.5.0")
    assert [device.boot() for _ in range(5)] == ["0.5.0"] * 3 + ["0.4.0"] * 2
    assert device.files() == before
    assert device.rollback()["version"] == "0.5.0" and device.rollback()["part"] == "app"
    assert (device.app / "blocked").read_text() == "0.5.0\n"
    assert "systemctl reboot --no-block" in device.fake.calls()


def test_a_version_that_runs_but_shows_nothing_is_given_up(device):
    device.unpack("0.5.0", system=False)
    device.run("flk-app", "activate", "0.5.0")
    device.run("flk-app", "good")
    device.unpack("0.6.0", system=False)
    device.run("flk-app", "activate", "0.6.0")
    assert device.boot() == "0.6.0"
    device.run("flk-app", "check")
    assert device.boot() == "0.5.0", "the version before, not the one from the installation"
    assert device.fake.calls().count("systemctl restart --no-block flk-agent.service flk-kiosk.service") == 1


def test_a_damaged_program_never_stops_the_device(device):
    device.unpack("0.5.0", system=False)
    device.run("flk-app", "activate", "0.5.0")
    device.run("flk-app", "good")
    (device.app / "0.5.0/flk").write_bytes(b"\x7fELF nonsense")
    assert device.boot() == "0.4.0"


def test_missing_packages_come_first(device):
    device.fake.command("dpkg-query", '[[ "$*" != *seatd* ]]  && echo "install ok installed"')
    device.unpack("0.5.0")
    (device.app / "0.5.0/system/usr/share/flk/packages").write_text("sway\nseatd\n")
    device.fake.command("apt-get", "exit 1")
    before = device.files()
    assert device.run("flk-app", "activate", "0.5.0").returncode != 0
    assert device.files() == before and device.boot() == "0.4.0"
    device.fake.command("apt-get")
    assert device.run("flk-app", "activate", "0.5.0").returncode == 0
    assert "apt-get install -y --no-install-recommends seatd" in device.fake.calls()


@pytest.mark.parametrize("works", [True, False])
def test_the_power_may_go_out_at_any_time(device, works):
    """Afterwards program and system files belong to the same version, and that one works."""
    device.unpack("0.5.0")
    old = device.files()
    subprocess.run(["cp", "-a", str(device.dir), f"{device.dir}-start"], check=True)

    def life():
        """An update, then starts. Between them a new version proves itself or is given up."""
        device.run("flk-app", "activate", "0.5.0")
        for _ in range(6):
            version = device.boot()
            if version == "0.5.0" and works and not (device.app / "0.5.0/applying").exists():
                device.run("flk-app", "good")
        return version

    life()
    new = device.files()
    steps = int((device.dir / "count").read_text())
    assert steps > 8
    for cut in range(1, steps + 1):
        subprocess.run(f'rm -rf "{device.dir}" && cp -a "{device.dir}-start" "{device.dir}"', shell=True, check=True)
        (device.dir / "cut").write_text(str(cut))
        version = life()
        assert int((device.dir / "count").read_text()) >= cut, "the power really went out"
        if version == "0.5.0":
            assert works and device.files() == new, f"cut {cut}"
        else:
            assert version == "0.4.0" and device.files() == old, f"cut {cut}"
        assert not (device.app / "trial").exists(), f"cut {cut}"


@pytest.fixture
def browser(device):
    """A device on which Debian offers version 2 of Chromium instead of version 1."""
    d = device.dir
    (d / "flk.conf").write_text("DAILY_REBOOT=false\n")
    (d / "status").write_text("1\n")
    device.fake.command("dpkg-query", f'for p in chromium chromium-common; do echo "installed $p $(cat {d}/status)"; done')
    device.fake.command("unattended-upgrade", f'[[ -f {d}/held ]] || cat {d}/offered > {d}/status')
    device.fake.command("apt-get", f'[[ "$1" != download ]] || touch "chromium_${{2#*=}}.deb"')
    device.fake.command("apt-cache", f'echo "  Candidate: $(cat {d}/offered)"')
    device.fake.command("apt-mark", f'if [[ $1 == hold ]]; then touch {d}/held; else rm -f {d}/held; fi')
    device.fake.command("dpkg", f'[[ "$1" != --force-confold ]] || basename "$3" .deb | cut -d _ -f 2 > {d}/status')
    device.fake.command("flk", "exit 0")
    (d / "offered").write_text("2\n")
    profile = d / "data/kiosk/chromium"
    (profile / "Default/Cache").mkdir(parents=True)
    (profile / "Default/Cookies").write_text("logged in\n")
    (profile / "Default/Cache/big").write_text("x")
    device.profile, device.status = profile, d / "status"
    device.night = lambda: device.run("flk-maintenance-update")
    return device


def test_a_browser_that_works_stays(browser):
    assert browser.night().returncode == 0
    assert browser.status.read_text() == "2\n" and "systemctl reboot" in browser.fake.calls()
    assert sorted(p.name for p in (browser.dir / "data/flk/debs").iterdir()) == ["1", "2"]
    browser.run("flk-browser", "good")
    browser.run("flk-browser", "check")
    assert browser.status.read_text() == "2\n" and browser.rollback() is None
    assert not (browser.dir / "data/flk/browser/profile").exists(), "the copy of the logins is not kept"


def test_a_browser_that_does_not_work_is_taken_back_with_its_profile(browser):
    browser.night()
    assert "flk update" not in browser.fake.calls(), "only one new part per night"
    (browser.profile / "Default/Cookies").write_text("changed by version 2\n")
    browser.run("flk-browser", "check")
    assert browser.status.read_text() == "1\n"
    assert (browser.profile / "Default/Cookies").read_text() == "logged in\n"
    assert not (browser.profile / "Default/Cache").exists(), "caches are not copied"
    assert (browser.rollback()["part"], browser.rollback()["version"]) == ("browser", "2")
    assert "apt-mark hold chromium chromium-common" in browser.fake.calls()
    browser.night()
    assert browser.status.read_text() == "1\n", "the same version is not installed again"
    (browser.dir / "offered").write_text("3\n")
    browser.night()
    assert browser.status.read_text() == "3\n", "but a newer one is"


def test_without_a_display_nothing_is_taken_back(browser):
    browser.night()
    flag = browser.dir / "run/flk/no-display"
    flag.write_text("")
    browser.run("flk-browser", "check")
    assert browser.status.read_text() == "2\n"
    flag.unlink()
    browser.run("flk-browser", "check")
    assert browser.status.read_text() == "1\n"


def test_a_failed_way_back_is_tried_again(browser):
    browser.night()
    browser.fake.command("dpkg", "exit 1")
    assert browser.run("flk-browser", "check").returncode == 1
    assert browser.fake.calls()[-1] == "systemctl start --no-block flk-kiosk.service"
    assert (browser.dir / "data/flk/browser/trial").exists()


def test_a_second_update_keeps_the_version_that_worked(browser):
    browser.night()
    (browser.dir / "offered").write_text("3\n")
    browser.night()
    browser.run("flk-browser", "check")
    assert browser.status.read_text() == "1\n"


def test_the_night_also_brings_the_app(browser):
    (browser.dir / "offered").write_text("1\n")
    browser.unpack("0.5.0", system=False)
    browser.fake.command("flk", "echo 0.5.0")
    assert browser.night().returncode == 0
    restart = "systemctl restart flk-app-check.timer flk-agent.service flk-kiosk.service"
    assert browser.fake.calls()[-1] == restart
    assert (browser.app / "trial").read_text() == "0.5.0 0\n"
    browser.fake.command("flk", "exit 1")
    assert browser.night().returncode == 0, "a server without an answer is no reason to report a failed system update"


def test_the_app_alone(browser):
    browser.unpack("0.5.0")
    browser.fake.command("flk", "echo 0.5.0")
    assert browser.run("flk-maintenance-update", "--app").returncode == 0
    assert browser.status.read_text() == "1\n"
    assert browser.fake.calls()[-1] == "systemctl reboot"
