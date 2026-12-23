"""Configuration, identity and offline desired-state cache helpers."""
from __future__ import annotations

import json
import os
import shlex
from pathlib import Path
from typing import Any

FLK_CONF_PATH = Path("/etc/flk/flk.conf")
IDENTITY_PATH = Path("/data/identity.json")
STATE_DIR = Path("/data/state")
DESIRED_CACHE_PATH = STATE_DIR / "desired-config.json"
LAST_UPDATE_PATH = STATE_DIR / "last-update.txt"

ALLOWED_MODES = {"drm", "wayland-osk"}
ALLOWED_ROTATIONS = {0, 90, 180, 270}
ALLOWED_DISPLAY_POWER = {"on", "off", "schedule"}


def load_shell_conf(path: Path = FLK_CONF_PATH) -> dict[str, str]:
    values: dict[str, str] = {}
    if not path.exists():
        return values
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, val = line.split("=", 1)
        key = key.strip()
        val = val.strip()
        try:
            parts = shlex.split(val)
            values[key] = parts[0] if parts else ""
        except ValueError:
            values[key] = val.strip('"').strip("'")
    return values


def write_shell_conf(updates: dict[str, str], path: Path = FLK_CONF_PATH) -> None:
    current = load_shell_conf(path)
    current.update(updates)
    lines = ["# Managed by flk-agent – persistent at /data/config/flk.conf"]
    for key, val in current.items():
        text = str(val)
        if not text.isprintable():
            raise ValueError(f"{key} contains control characters")
        # The file is sourced by root shell scripts, so values must be inert there.
        lines.append(f"{key}={shlex.quote(text)}")
    target = path.resolve() if path.is_symlink() else path
    target.parent.mkdir(parents=True, exist_ok=True)
    tmp = target.with_suffix(".tmp")
    tmp.write_text("\n".join(lines) + "\n", encoding="utf-8")
    os.replace(tmp, target)


def load_identity(path: Path = IDENTITY_PATH) -> dict[str, str]:
    if path.exists():
        try:
            return json.loads(path.read_text(encoding="utf-8"))
        except json.JSONDecodeError:
            pass
    hostname = os.uname().nodename
    return {"device_id": hostname, "interface": "unknown", "mac": "00:00:00:00:00:00"}


def load_desired_cache() -> dict[str, Any]:
    if DESIRED_CACHE_PATH.exists():
        try:
            return json.loads(DESIRED_CACHE_PATH.read_text(encoding="utf-8"))
        except json.JSONDecodeError:
            return {}
    return {}


def save_desired_cache(cfg: dict[str, Any]) -> None:
    STATE_DIR.mkdir(parents=True, exist_ok=True)
    tmp = DESIRED_CACHE_PATH.with_suffix(".tmp")
    tmp.write_text(json.dumps(cfg, indent=2, sort_keys=True), encoding="utf-8")
    os.replace(tmp, DESIRED_CACHE_PATH)
