"""System health & telemetry collector for FLK."""
from __future__ import annotations

import os
import socket
import subprocess
import time
from pathlib import Path
from typing import Any

import psutil

from .config import LAST_UPDATE_PATH
from .display import get_display_status


def _primary_ip() -> str:
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            s.connect(("1.1.1.1", 80))
            return s.getsockname()[0]
    except OSError:
        return "0.0.0.0"


def _cpu_temp_c() -> float | None:
    try:
        temps = psutil.sensors_temperatures()
        for key in ("coretemp", "k10temp", "acpitz"):
            if key in temps and temps[key]:
                return round(float(temps[key][0].current), 1)
    except Exception:
        pass
    return None


def _last_update() -> str | None:
    if LAST_UPDATE_PATH.exists():
        return LAST_UPDATE_PATH.read_text(encoding="utf-8").strip() or None
    return None


def _service_active(name: str) -> bool:
    try:
        res = subprocess.run(
            ["systemctl", "is-active", "--quiet", name],
            check=False,
            timeout=3,
        )
        return res.returncode == 0
    except Exception:
        return False


def _is_root_ro() -> bool:
    try:
        for line in Path("/proc/mounts").read_text(encoding="utf-8").splitlines():
            parts = line.split()
            if len(parts) >= 3 and parts[1] == "/":
                return parts[2] == "overlay" or "ro" in parts[3].split(",")
    except Exception:
        pass
    return False


def collect_state(identity: dict[str, str], conf: dict[str, str], display_state: str) -> dict[str, Any]:
    disk = psutil.disk_usage("/data") if Path("/data").exists() else psutil.disk_usage("/")
    return {
        "online": True,
        "device_id": identity.get("device_id"),
        "mac": identity.get("mac"),
        "interface": identity.get("interface"),
        "hostname": os.uname().nodename,
        "ip": _primary_ip(),
        "uptime_s": int(time.time() - psutil.boot_time()),
        "cpu_pct": psutil.cpu_percent(interval=None),
        "mem_pct": psutil.virtual_memory().percent,
        "cpu_temp_c": _cpu_temp_c(),
        "data_disk_pct": disk.percent,
        "root_readonly": _is_root_ro(),
        "mode": conf.get("MODE", "drm"),
        "player_url": conf.get("PLAYER_URL", ""),
        "resolution": conf.get("DISPLAY_RESOLUTION", ""),
        "rotation": conf.get("DISPLAY_ROTATION", "0"),
        "display_power": display_state,
        "kiosk_service_active": _service_active("flk-kiosk.service"),
        "kiosk_ctl_status": get_display_status(),
        "last_update": _last_update(),
    }
