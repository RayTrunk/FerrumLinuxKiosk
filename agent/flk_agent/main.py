"""FLK – Main agent loop: MQTT over TLS, config sync, offline display schedule & watchdog."""
from __future__ import annotations

import json
import logging
import os
import signal
import socket
import ssl
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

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
from .display import apply_display_power, is_in_dark_window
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
        self.current_display_power = "on"
        self.client: mqtt.Client | None = None

    def apply_config(self, payload: dict[str, Any]) -> list[str]:
        """Validate and apply desired config safely. Returns list of changed keys."""
        updates: dict[str, str] = {}
        restart_kiosk = False

        mode = payload.get("mode")
        if mode in ALLOWED_MODES and mode != self.conf.get("MODE"):
            updates["MODE"] = mode
            restart_kiosk = True

        player_url = payload.get("player_url")
        if isinstance(player_url, str) and player_url.startswith(("https://", "http://")):
            if player_url != self.conf.get("PLAYER_URL"):
                updates["PLAYER_URL"] = player_url
                restart_kiosk = True

        resolution = payload.get("resolution")
        if isinstance(resolution, str) and resolution and resolution != self.conf.get("DISPLAY_RESOLUTION"):
            updates["DISPLAY_RESOLUTION"] = resolution

        rotation = payload.get("rotation")
        if isinstance(rotation, int) and rotation in ALLOWED_ROTATIONS:
            if str(rotation) != self.conf.get("DISPLAY_ROTATION"):
                updates["DISPLAY_ROTATION"] = str(rotation)
                restart_kiosk = True

        display_power = payload.get("display_power")
        if display_power in ALLOWED_DISPLAY_POWER:
            updates["DISPLAY_POWER"] = display_power

        schedule = payload.get("schedule")
        if isinstance(schedule, dict):
            if "dark_start" in schedule:
                updates["DARK_START"] = str(schedule["dark_start"])
            if "dark_end" in schedule:
                updates["DARK_END"] = str(schedule["dark_end"])

        if "debug_inspector" in payload:
            updates["DEBUG_INSPECTOR"] = "true" if payload["debug_inspector"] else "false"
            restart_kiosk = True

        self.desired.update(payload)
        save_desired_cache(self.desired)

        if updates:
            write_shell_conf(updates)
            self.conf = load_shell_conf()
            log.info("Applied config updates: %s", list(updates.keys()))

        if restart_kiosk:
            log.info("Restarting flk-kiosk.service to apply updated settings...")
            subprocess.run(["systemctl", "restart", "flk-kiosk.service"], check=False, timeout=15)

        self.evaluate_schedule()
        return list(updates.keys())

    def evaluate_schedule(self) -> None:
        power_mode = self.desired.get("display_power", self.conf.get("DISPLAY_POWER", "on"))
        if power_mode == "on":
            target = "on"
        elif power_mode == "off":
            target = "off"
        else:
            schedule = self.desired.get("schedule") or {
                "dark_start": self.conf.get("DARK_START", "22:00"),
                "dark_end": self.conf.get("DARK_END", "06:00"),
            }
            target = "off" if is_in_dark_window(schedule) else "on"

        if target != self.current_display_power:
            log.info("Display power transition: %s -> %s", self.current_display_power, target)
            self.current_display_power = apply_display_power(target)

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
                self.current_display_power = apply_display_power("on")
                result["detail"] = self.current_display_power
            elif action == "display_off":
                self.current_display_power = apply_display_power("off")
                result["detail"] = self.current_display_power
            elif action == "update_now":
                subprocess.Popen(["/usr/local/sbin/flk-maintenance-update"])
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
            try:
                data = json.loads(msg.payload.decode("utf-8"))
            except Exception as exc:
                log.warning("Invalid JSON on %s: %s", msg.topic, exc)
                return

            if msg.topic.endswith("/config"):
                changed = self.apply_config(data)
                cli.publish(
                    f"{self.topic_base}/cmd/ack",
                    json.dumps({"type": "config", "ok": True, "changed": changed}),
                    qos=1,
                )
                self._publish_state()
            elif msg.topic.endswith("/cmd"):
                ack = self.handle_command(data)
                cli.publish(f"{self.topic_base}/cmd/ack", json.dumps(ack), qos=1)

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
