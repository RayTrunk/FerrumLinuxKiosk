"""FLK – Main agent loop: MQTT over TLS, config sync, offline display schedule & watchdog."""
from __future__ import annotations

import json
import logging
import os
import re
import signal
import socket
import ssl
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

import paho.mqtt.client as mqtt

from .config import (
    ALLOWED_DISPLAY_POWER,
    ALLOWED_MODES,
    ALLOWED_ROTATIONS,
    load_desired_cache,
    load_identity,
    load_shell_conf,
    save_desired_cache,
    write_shell_conf,
)
from .display import apply_display_power, is_in_dark_window, parse_hhmm
from .health import collect_state

logging.basicConfig(
    level=logging.INFO,
    format="%(asctime)s [flk-agent] %(levelname)s: %(message)s",
)
log = logging.getLogger("flk-agent")

CERT_DIR = Path("/data/certs")
CA_FILE = CERT_DIR / "ca.crt"
CLIENT_CERT = CERT_DIR / "client.crt"
CLIENT_KEY = CERT_DIR / "client.key"
TOKEN_FILE = CERT_DIR / "mqtt-token.txt"

CONF_KEYS = {
    "mode": "MODE",
    "player_url": "PLAYER_URL",
    "resolution": "DISPLAY_RESOLUTION",
    "rotation": "DISPLAY_ROTATION",
    "display_power": "DISPLAY_POWER",
    "debug_inspector": "DEBUG_INSPECTOR",
}
RESTART_KEYS = {"MODE", "PLAYER_URL", "DISPLAY_RESOLUTION", "DISPLAY_ROTATION", "DEBUG_INSPECTOR"}
RESOLUTION_RE = re.compile(r"\d{3,5}x\d{3,5}(@\d{2,3})?")


def _is_player_url(value: Any) -> bool:
    if not isinstance(value, str) or not value.isprintable() or " " in value:
        return False
    try:
        parts = urlsplit(value)
    except ValueError:
        return False
    return parts.scheme in ("http", "https") and bool(parts.hostname)


def _is_schedule(value: Any) -> bool:
    if not isinstance(value, dict):
        return False
    times = (value.get("dark_start"), value.get("dark_end"))
    if not all(isinstance(t, str) and parse_hhmm(t) for t in times):
        return False
    days = value.get("days")
    return days is None or (isinstance(days, list) and all(type(d) is int and 0 <= d <= 6 for d in days))


VALIDATORS = {
    "mode": lambda v: isinstance(v, str) and v in ALLOWED_MODES,
    "player_url": _is_player_url,
    "resolution": lambda v: isinstance(v, str) and RESOLUTION_RE.fullmatch(v) is not None,
    "rotation": lambda v: type(v) is int and v in ALLOWED_ROTATIONS,
    "display_power": lambda v: isinstance(v, str) and v in ALLOWED_DISPLAY_POWER,
    "schedule": _is_schedule,
    "debug_inspector": lambda v: isinstance(v, bool),
}


def validate_config(payload: dict[str, Any]) -> dict[str, Any]:
    return {key: val for key, val in payload.items() if key in VALIDATORS and VALIDATORS[key](val)}


def _conf_value(value: Any) -> str:
    return str(value).lower() if isinstance(value, bool) else str(value)


def sd_notify(message: str) -> None:
    addr = os.environ.get("NOTIFY_SOCKET")
    if not addr:
        return
    if addr.startswith("@"):
        addr = "\0" + addr[1:]
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as sock:
            sock.connect(addr)
            sock.sendall(message.encode("utf-8"))
    except OSError:
        pass


class FlkAgent:
    def __init__(self) -> None:
        self.running = True
        self.identity = load_identity()
        self.conf = load_shell_conf()
        self.desired = load_desired_cache()
        self.device_id = self.identity["device_id"]
        self.tenant_id = self.conf.get("TENANT_ID", "default")
        self.topic_base = f"flk/{self.tenant_id}/{self.device_id}"
        self.current_display_power = "unknown"
        self.configured_power: str | None = None
        self.manual_power: str | None = None
        self.power_lock = threading.Lock()
        self.client: mqtt.Client | None = None

    def apply_config(self, payload: dict[str, Any]) -> list[str]:
        """Apply the valid parts of a desired config. Returns the changed keys."""
        valid = validate_config(payload)
        rejected = sorted(set(payload) - set(valid))
        if rejected:
            log.warning("Ignoring invalid config fields: %s", rejected)

        wanted = {CONF_KEYS[key]: _conf_value(val) for key, val in valid.items() if key in CONF_KEYS}
        schedule = valid.get("schedule")
        if schedule:
            wanted["DARK_START"] = schedule["dark_start"]
            wanted["DARK_END"] = schedule["dark_end"]
        updates = {key: val for key, val in wanted.items() if val != self.conf.get(key)}

        # The broker resends the retained config on every reconnect, so only a real
        # change may end a manual display_on/display_off.
        if any(valid.get(key, self.desired.get(key)) != self.desired.get(key) for key in ("display_power", "schedule")):
            self.manual_power = None

        if updates:
            write_shell_conf(updates)
            self.conf = load_shell_conf()
            log.info("Applied config updates: %s", list(updates))

        if valid and valid != {key: self.desired.get(key) for key in valid}:
            self.desired.update(valid)
            save_desired_cache(self.desired)

        if RESTART_KEYS & updates.keys():
            log.info("Restarting flk-kiosk.service to apply updated settings...")
            subprocess.run(["systemctl", "restart", "flk-kiosk.service"], check=False, timeout=15)

        self.evaluate_schedule()
        return list(updates)

    def _configured_power(self) -> str:
        power_mode = self.desired.get("display_power", self.conf.get("DISPLAY_POWER", "on"))
        if power_mode in ("on", "off"):
            return power_mode
        schedule = self.desired.get("schedule") or {
            "dark_start": self.conf.get("DARK_START", "22:00"),
            "dark_end": self.conf.get("DARK_END", "06:00"),
        }
        return "off" if is_in_dark_window(schedule) else "on"

    def evaluate_schedule(self) -> None:
        with self.power_lock:
            configured = self._configured_power()
            if configured != self.configured_power:
                self.manual_power = None
                self.configured_power = configured
            target = self.manual_power or configured
            if target != self.current_display_power:
                log.info("Display power transition: %s -> %s", self.current_display_power, target)
                self.current_display_power = apply_display_power(target)

    def _set_manual_power(self, target: str) -> str:
        """Hold a display state until the schedule switches or the config changes."""
        with self.power_lock:
            self.configured_power = self._configured_power()
            self.manual_power = target
            self.current_display_power = apply_display_power(target)
            return self.current_display_power

    def handle_command(self, cmd: dict[str, Any]) -> dict[str, Any]:
        """Execute strictly whitelisted commands only."""
        action = str(cmd.get("action", "")).strip()
        req_id = cmd.get("id")
        result = {"id": req_id, "action": action, "ok": True, "detail": ""}

        try:
            if action == "reload":
                subprocess.run(["systemctl", "restart", "flk-kiosk.service"], check=True, timeout=15)
                result["detail"] = "kiosk restarted"
            elif action == "reboot":
                subprocess.Popen(["systemctl", "reboot"])
                result["detail"] = "reboot initiated"
            elif action == "display_on":
                result["detail"] = self._set_manual_power("on")
            elif action == "display_off":
                result["detail"] = self._set_manual_power("off")
            elif action == "update_now":
                subprocess.run(["systemctl", "start", "--no-block", "flk-maintenance.service"], check=True, timeout=15)
                result["detail"] = "maintenance update triggered"
            elif action == "logs":
                out = subprocess.run(
                    ["journalctl", "-u", "flk-kiosk.service", "-u", "flk-agent.service", "-n", "40", "--no-pager"],
                    capture_output=True,
                    text=True,
                    timeout=10,
                )
                result["detail"] = out.stdout[-4000:]
            elif action == "ping":
                result["detail"] = "pong"
            else:
                result["ok"] = False
                result["detail"] = f"unknown action: {action}"
        except Exception as exc:
            result["ok"] = False
            result["detail"] = str(exc)

        return result

    def handle_message(self, client: mqtt.Client, topic: str, raw: bytes) -> None:
        """Process one message. Must not raise: that would end paho's network thread."""
        try:
            data = json.loads(raw)
            if not isinstance(data, dict):
                raise ValueError("payload is not a JSON object")
            if topic.endswith("/config"):
                ack = {"type": "config", "ok": True, "changed": self.apply_config(data)}
            else:
                ack = self.handle_command(data)
        except Exception as exc:
            log.exception("Failed to process message on %s", topic)
            ack = {"ok": False, "detail": str(exc)}
        client.publish(f"{self.topic_base}/cmd/ack", json.dumps(ack), qos=1)
        self._publish_state()

    def _publish_state(self) -> None:
        if not self.client or not self.client.is_connected():
            return
        payload = collect_state(self.identity, self.conf, self.current_display_power)
        self.client.publish(f"{self.topic_base}/state", json.dumps(payload), qos=1, retain=True)

    def _connect_mqtt(self) -> mqtt.Client | None:
        host = self.conf.get("MQTT_HOST", "")
        if not host or host.endswith(".invalid"):
            log.info("MQTT_HOST not configured yet (%s). Running in offline schedule mode.", host)
            return None

        port = int(self.conf.get("MQTT_PORT", "8883"))
        use_tls = self.conf.get("MQTT_TLS", "true").lower() == "true"

        client = mqtt.Client(client_id=self.device_id, protocol=mqtt.MQTTv311)
        client.will_set(
            f"{self.topic_base}/state",
            json.dumps({"online": False, "device_id": self.device_id}),
            qos=1,
            retain=True,
        )

        if TOKEN_FILE.exists():
            token = TOKEN_FILE.read_text(encoding="utf-8").strip()
            client.username_pw_set(self.device_id, token)

        if use_tls:
            ctx = ssl.create_default_context(cafile=str(CA_FILE) if CA_FILE.exists() else None)
            if CLIENT_CERT.exists() and CLIENT_KEY.exists():
                ctx.load_cert_chain(certfile=str(CLIENT_CERT), keyfile=str(CLIENT_KEY))
            client.tls_set_context(ctx)

        def on_connect(cli: mqtt.Client, _userdata: Any, _flags: Any, rc: int) -> None:
            if rc == 0:
                log.info("Connected to MQTT broker %s:%s as %s", host, port, self.topic_base)
                cli.subscribe(f"{self.topic_base}/config", qos=1)
                cli.subscribe(f"{self.topic_base}/cmd", qos=1)
                self._publish_state()
            else:
                log.warning("MQTT connect failed with rc=%s", rc)

        def on_message(cli: mqtt.Client, _userdata: Any, msg: mqtt.MQTTMessage) -> None:
            self.handle_message(cli, msg.topic, msg.payload)

        client.on_connect = on_connect
        client.on_message = on_message
        client.reconnect_delay_set(min_delay=2, max_delay=60)
        client.connect_async(host, port, keepalive=30)
        client.loop_start()
        return client

    def run(self) -> None:
        sd_notify("READY=1")
        self.evaluate_schedule()
        self.client = self._connect_mqtt()
        last_telemetry = 0.0

        while self.running:
            now = time.monotonic()
            self.evaluate_schedule()
            if now - last_telemetry >= 30.0:
                self._publish_state()
                last_telemetry = now
            sd_notify("WATCHDOG=1")
            time.sleep(5.0)

        if self.client:
            self.client.loop_stop()
            self.client.disconnect()


def main() -> int:
    agent = FlkAgent()

    def _stop(_sig: int, _frame: Any) -> None:
        agent.running = False

    signal.signal(signal.SIGTERM, _stop)
    signal.signal(signal.SIGINT, _stop)
    agent.run()
    return 0


if __name__ == "__main__":
    sys.exit(main())
