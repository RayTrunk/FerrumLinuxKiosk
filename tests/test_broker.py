"""Starts the real server with Mosquitto."""
import base64
import json
import os
import signal
import socket
import ssl
import subprocess
import sys
import time
from pathlib import Path

import httpx
import paho.mqtt.client as mqtt
import pytest

from test_web import Device

API = Path(__file__).resolve().parent.parent / "server" / "api"
PASSWORD = "correct horse battery"


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def until(check, seconds=8):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if result := check():
            return result
        time.sleep(0.05)
    raise AssertionError("timeout")


class Server:
    def __init__(self, folder, scheme="https"):
        self.web, self.port, self.folder = free_port(), free_port(), folder
        self.http = httpx.Client(base_url=f"{scheme}://127.0.0.1:{self.web}", headers={"X-FLK": "1"}, verify=False)
        self.start()

    def start(self):
        env = {**os.environ, "FLK_DATA": f"{self.folder}/data", "FLK_RUN": f"{self.folder}/run", "FLK_WEB_PORT": str(self.web),
               "FLK_WEB_ADDRESS": "127.0.0.1", "FLK_MQTT_PORT": str(self.port)}  # fmt: skip
        self.process = subprocess.Popen([sys.executable, API / "main.py"], env=env)
        until(self.ready)

    def ready(self):
        try:
            return self.http.get("/health").json()["mqtt_connected"]
        except httpx.TransportError:
            return False

    def stop(self):
        self.process.terminate()
        return self.process.wait(10)

    def add(self, device_id):
        device = Device(self.http, self.http.post("/api/v1/pairing").json()["code"], device_id)
        return device.open(device.finish())


class Client:
    def __init__(self, server, device_id, access):
        self.got, self.reasons, self.closed = [], [], []
        self.mqtt = mqtt.Client(mqtt.CallbackAPIVersion.VERSION2, client_id=device_id, protocol=mqtt.MQTTv311)
        self.mqtt.username_pw_set(device_id, access["password"])
        context = ssl.create_default_context(cadata=access["ca"])
        context.check_hostname = False
        self.mqtt.tls_set_context(context)
        self.mqtt.on_connect = lambda *a: self.reasons.append(str(a[3]))
        self.mqtt.on_disconnect = lambda *a: self.closed.append(1)
        self.mqtt.on_message = lambda *a: self.got.append((a[2].topic, a[2].payload))
        self.mqtt.connect("127.0.0.1", server.port)
        self.mqtt.loop_start()
        until(lambda: self.reasons)


@pytest.fixture(scope="module")
def server(tmp_path_factory):
    server = Server(tmp_path_factory.mktemp("server"))
    assert server.http.post("/api/v1/setup", json={"password": PASSWORD}).status_code == 200
    yield server
    server.stop()


def test_a_device_is_controlled_and_isolated(server):
    one = Client(server, "FLK-1", server.add("FLK-1"))
    two = Client(server, "FLK-2", server.add("FLK-2"))
    assert one.reasons == two.reasons == ["Success"], "both got in, adding the second did not disturb the first"
    assert not one.closed
    for topic in ("flk/#", "flk/default/FLK-1/config", "flk/default/FLK-1/cmd"):
        one.mqtt.subscribe(topic, 1)
        two.mqtt.subscribe(topic, 1)
    two.mqtt.publish("flk/default/FLK-1/state", b'{"online": true, "forged": 1}', 1)
    two.mqtt.publish("flk/default/FLK-1/cmd", b'{"action": "reboot"}', 1)
    one.mqtt.publish("flk/default/FLK-1/state", b'{"online": true, "volume": 7}', 1, retain=True)
    states = lambda: {d["id"]: d["state"] for d in server.http.get("/api/v1/devices").json()}
    until(lambda: (states()["FLK-1"] or {}).get("volume") == 7)
    assert states()["FLK-2"] is None

    server.http.put("/api/v1/tenants/default/devices/FLK-1/config", json={"rotation": 90})
    until(lambda: any(json.loads(p).get("rotation") == 90 for _, p in one.got))
    time.sleep(0.3)
    assert [p for _, p in one.got if b"reboot" in p] == []
    assert two.got == []

    assert server.http.delete("/api/v1/devices/FLK-2").status_code == 200
    until(lambda: two.closed)
    until(lambda: two.reasons[-1] == "Not authorized")
    assert not one.closed
    two.mqtt.loop_stop()

    # Everything is still there after a restart, and the device comes back by itself.
    assert server.stop() == 0
    until(lambda: one.closed)
    server.start()
    assert states().keys() == {"FLK-1"}
    until(lambda: len(one.reasons) > 1 and one.reasons[-1] == "Success")
    assert states()["FLK-1"]["volume"] == 7
    one.mqtt.loop_stop()


def test_private_files_are_private(server):
    for folder in (Path(server.folder, "data"), Path(server.folder, "run")):
        assert folder.stat().st_mode & 0o077 == 0
        for path in folder.rglob("*"):
            assert path.is_socket() or path.stat().st_mode & 0o077 == 0, path


def test_the_server_ends_when_the_broker_dies(tmp_path):
    server = Server(tmp_path)
    children = Path(f"/proc/{server.process.pid}/task/{server.process.pid}/children").read_text().split()
    os.kill(int(children[0]), signal.SIGKILL)
    assert server.process.wait(10) == 1
