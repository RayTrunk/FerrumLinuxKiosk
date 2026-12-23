import datetime as dt
import json
import subprocess
from types import SimpleNamespace

import pytest

from flk_agent import config, display, main

BASE_CONF = 'MODE="drm"\nPLAYER_URL="https://a.example/player"\nDISPLAY_POWER="on"\nDEBUG_INSPECTOR="false"\n'


class FakeMqtt:
    def __init__(self):
        self.published = []

    def is_connected(self):
        return False

    def publish(self, topic, payload, **_):
        self.published.append((topic, json.loads(payload)))


@pytest.fixture
def conf(tmp_path, monkeypatch):
    path = tmp_path / "flk.conf"
    path.write_text(BASE_CONF, encoding="utf-8")
    monkeypatch.setattr(config, "STATE_DIR", tmp_path)
    monkeypatch.setattr(config, "DESIRED_CACHE_PATH", tmp_path / "desired.json")
    monkeypatch.setattr(main, "load_identity", lambda: {"device_id": "FLK-TEST01"})
    monkeypatch.setattr(main, "load_shell_conf", lambda: config.load_shell_conf(path))
    monkeypatch.setattr(main, "write_shell_conf", lambda updates: config.write_shell_conf(updates, path))
    return path


@pytest.fixture
def power(monkeypatch):
    log = []
    monkeypatch.setattr(main, "apply_display_power", lambda target: log.append(target) or target)
    return log


@pytest.fixture
def commands(monkeypatch):
    log = []
    fake = SimpleNamespace(run=lambda args, **_: log.append(args), Popen=lambda args, **_: log.append(args))
    monkeypatch.setattr(main, "subprocess", fake)
    return log


@pytest.fixture
def agent(conf, power, commands):
    return main.FlkAgent()


def source(path, name):
    out = subprocess.run(
        ["bash", "-c", f'source "$0"; printf %s "${name}"', str(path)], capture_output=True, text=True, check=True
    )
    return out.stdout


@pytest.mark.parametrize("value", ["https://x/$(echo pwned)", "https://x/`id`", "a\\", "it's \"quoted\"", "$HOME"])
def test_conf_values_reach_the_shell_literally(tmp_path, value):
    path = tmp_path / "flk.conf"
    config.write_shell_conf({"PLAYER_URL": value}, path)
    assert source(path, "PLAYER_URL") == value
    assert config.load_shell_conf(path)["PLAYER_URL"] == value


def test_conf_rejects_line_breaks(tmp_path):
    with pytest.raises(ValueError):
        config.write_shell_conf({"PLAYER_URL": "https://x\nMODE=evil"}, tmp_path / "flk.conf")


@pytest.mark.parametrize(
    "payload",
    [
        {"player_url": "https://x/a b"},
        {"player_url": "https://x\nMODE=evil"},
        {"player_url": "https://"},
        {"resolution": "$(id)"},
        {"rotation": 45},
        {"mode": ["drm"]},
        {"schedule": {"dark_start": "25:00", "dark_end": "06:00"}},
        {"schedule": {"dark_start": "22:00", "dark_end": "06:00", "days": [7]}},
        {"debug_inspector": "false"},
    ],
)
def test_invalid_config_is_ignored(agent, conf, payload):
    assert agent.apply_config(payload) == []
    assert conf.read_text(encoding="utf-8") == BASE_CONF
    assert agent.desired == {}


def test_valid_config_is_stored(agent, conf):
    changed = agent.apply_config({"resolution": "3840x2160@60", "rotation": 90})
    assert sorted(changed) == ["DISPLAY_RESOLUTION", "DISPLAY_ROTATION"]
    assert source(conf, "DISPLAY_RESOLUTION") == "3840x2160@60"


@pytest.mark.parametrize(
    "payload", [{"rotation": 90}, {"resolution": "1280x720"}, {"debug_inspector": True}, {"mode": "wayland-osk"}]
)
def test_kiosk_restarts_once_for_repeated_config(agent, commands, payload):
    for _ in range(3):
        agent.apply_config(payload)
    assert commands == [["systemctl", "restart", "flk-kiosk.service"]]


def test_unchanged_debug_inspector_does_not_restart(agent, commands):
    agent.apply_config({"debug_inspector": False})
    assert commands == []


def test_display_state_is_applied_on_startup(agent, power):
    agent.evaluate_schedule()
    agent.evaluate_schedule()
    assert power == ["on"]


def test_display_off_command_holds(agent, power):
    agent.evaluate_schedule()
    agent.handle_command({"action": "display_off"})
    agent.evaluate_schedule()
    assert power == ["on", "off"]


def test_repeated_config_keeps_manual_display_state(agent, power):
    agent.apply_config({"display_power": "on"})
    agent.handle_command({"action": "display_off"})
    agent.apply_config({"display_power": "on"})
    assert power[-1] == "off"


def test_changed_config_overrides_manual_display_state(agent, power):
    agent.apply_config({"display_power": "off"})
    agent.handle_command({"action": "display_on"})
    agent.apply_config({"display_power": "schedule", "schedule": {"dark_start": "00:00", "dark_end": "23:59"}})
    assert agent.manual_power is None


def test_manual_display_state_ends_at_next_schedule_switch(agent, power, monkeypatch):
    dark = {"now": False}
    monkeypatch.setattr(main, "is_in_dark_window", lambda _schedule: dark["now"])
    agent.apply_config({"display_power": "schedule"})
    agent.handle_command({"action": "display_off"})
    agent.evaluate_schedule()
    assert power[-1] == "off"
    dark["now"] = True
    agent.evaluate_schedule()
    dark["now"] = False
    agent.evaluate_schedule()
    assert power[-1] == "on"


@pytest.mark.parametrize(
    "now, dark",
    [
        (dt.datetime(2026, 12, 18, 21, 59), False),
        (dt.datetime(2026, 12, 18, 23, 0), True),
        (dt.datetime(2026, 12, 19, 2, 0), True),
        (dt.datetime(2026, 12, 19, 6, 0), False),
        (dt.datetime(2026, 12, 19, 23, 0), False),
        (dt.datetime(2026, 12, 18, 2, 0), False),
    ],
)
def test_overnight_window_belongs_to_its_start_day(now, dark):
    friday_night = {"dark_start": "22:00", "dark_end": "06:00", "days": [4]}
    assert display.is_in_dark_window(friday_night, now) is dark


@pytest.mark.parametrize("topic", ["config", "cmd"])
@pytest.mark.parametrize("raw", [b"[1]", b"null", b"not json", b"\xff"])
def test_malformed_message_does_not_raise(agent, topic, raw):
    client = FakeMqtt()
    agent.handle_message(client, f"{agent.topic_base}/{topic}", raw)
    assert [p["ok"] for _, p in client.published] == [False]


def test_failing_handler_reports_error(agent, monkeypatch):
    def fail(_updates):
        raise OSError("disk full")

    monkeypatch.setattr(main, "write_shell_conf", fail)
    client = FakeMqtt()
    agent.handle_message(client, f"{agent.topic_base}/config", b'{"rotation": 90}')
    assert client.published[-1][1]["ok"] is False


def test_command_is_acknowledged(agent):
    client = FakeMqtt()
    agent.handle_message(client, f"{agent.topic_base}/cmd", b'{"id": "1", "action": "ping"}')
    assert client.published == [
        (f"{agent.topic_base}/cmd/ack", {"id": "1", "action": "ping", "ok": True, "detail": "pong"})
    ]


def test_update_runs_outside_the_agent_service(agent, commands):
    agent.handle_command({"action": "update_now"})
    assert commands == [["systemctl", "start", "--no-block", "flk-maintenance.service"]]
