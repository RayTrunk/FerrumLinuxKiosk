"""Display power and offline dark-hours schedule control."""
from __future__ import annotations

import datetime as dt
import subprocess
from typing import Any


def parse_hhmm(value: str) -> tuple[int, int] | None:
    try:
        parts = value.strip().split(":")
        if len(parts) != 2:
            return None
        hour, minute = int(parts[0]), int(parts[1])
        if 0 <= hour <= 23 and 0 <= minute <= 59:
            return hour, minute
    except ValueError:
        return None
    return None


def is_in_dark_window(schedule: dict[str, Any], now: dt.datetime | None = None) -> bool:
    """Returns True when the current local time falls inside the dark (off) window."""
    if not schedule:
        return False
    start = parse_hhmm(str(schedule.get("dark_start", "")))
    end = parse_hhmm(str(schedule.get("dark_end", "")))
    if not start or not end or start == end:
        return False

    now = now or dt.datetime.now()
    cur = now.hour * 60 + now.minute
    s_min = start[0] * 60 + start[1]
    e_min = end[0] * 60 + end[1]

    start_day = now.weekday()
    if s_min < e_min:
        in_window = s_min <= cur < e_min
    else:
        in_window = cur >= s_min or cur < e_min
        if cur < e_min:
            # The early hours belong to the window that opened the evening before.
            start_day = (start_day - 1) % 7

    days = schedule.get("days")  # 0=Mon .. 6=Sun
    return in_window and (not days or start_day in days)


def apply_display_power(target: str) -> str:
    action = "on" if target == "on" else "off"
    try:
        subprocess.run(
            ["/usr/local/sbin/flk-display-ctl", action],
            check=False,
            timeout=10,
            capture_output=True,
        )
        return action
    except Exception:
        return "error"


def get_display_status() -> str:
    try:
        res = subprocess.run(
            ["/usr/local/sbin/flk-display-ctl", "status"],
            check=False,
            timeout=5,
            capture_output=True,
            text=True,
        )
        return res.stdout.strip() or "unknown"
    except Exception:
        return "unknown"
