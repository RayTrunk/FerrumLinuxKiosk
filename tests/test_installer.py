"""The USB installer must never erase a disk that nobody has released."""

import re
import subprocess
from pathlib import Path

INSTALLER = Path(__file__).resolve().parent.parent / "installer"


def answers():
    text = (INSTALLER / "preseed.cfg").read_text().replace("\\\n", "")
    return {" ".join(m[1].split()): m[2].strip() for m in re.finditer(r"^d-i (\S+) \w+ ?(.*)$", text, re.M)}


def early_command(tmp_path, flk):
    """Runs the command before partitioning and returns the settings it made. Any file counts as a disk."""
    for name, body in {"flk": flk, "debconf-set": f'echo "$*" >> "{tmp_path}/set"'}.items():
        path = tmp_path / name
        path.write_text(f"#!/bin/sh\n{body}\n")
        path.chmod(0o755)
    command = answers()["partman/early_command"].replace("! -b", "! -e")
    try:
        subprocess.run(["sh", "-c", command], env={"PATH": f"{tmp_path}:/usr/bin:/bin"}, timeout=2, check=True)
    except subprocess.TimeoutExpired:
        assert not (tmp_path / "set").exists()
        return None
    return (tmp_path / "set").read_text().splitlines()


def test_the_released_disk_is_used(tmp_path):
    disk = tmp_path / "disk"
    disk.touch()
    flk = f'[ "$*" = "installer ask" ] && echo {disk}'
    assert early_command(tmp_path, flk) == [f"partman-auto/disk {disk}", f"grub-installer/bootdev {disk}"]


def test_without_an_answer_the_installer_stops(tmp_path):
    for flk in ("exit 1", "echo", "echo /dev/missing", "kill -9 $$"):
        assert early_command(tmp_path, flk) is None, flk


def test_no_disk_is_set_in_advance():
    assert not {"partman-auto/disk", "grub-installer/bootdev"} & answers().keys()


def test_the_start_menu_goes_on_with_the_disk():
    menu = (INSTALLER / "grub.cfg").read_text()
    assert re.findall(r"^set (?:default|timeout)=(\d+)$", menu, re.M) == ["0", "30"]
    first, second = re.findall(r'^menuentry "([^"]+)" \{\n(.*?)^\}', menu, re.M | re.S)
    assert first[0] == "Start from the disk" and "linux" not in first[1]
    assert "erases the disk" in second[0] and "vmlinuz" in second[1]


def test_only_the_iso_that_says_so_installs_without_a_question():
    build = (INSTALLER / "build-iso.sh").read_text()
    assert 'NAME="flk-${VERSION}-unattended-ERASES-THE-DISK.iso"' in build
    assert '[[ "${UNATTENDED}" -eq 0 ]] || EXTRA="flk.unattended"' in build
    assert "flk.unattended" not in (INSTALLER / "grub.cfg").read_text()
    workflow = INSTALLER.parent / ".github/workflows/release.yml"
    assert "--unattended" not in workflow.read_text()
