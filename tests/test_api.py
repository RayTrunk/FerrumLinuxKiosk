import base64
import json

import pytest
from fastapi.testclient import TestClient

import app as api
from store import Store

KEY = {"X-API-Key": "secret"}
DEVICE = "/api/v1/tenants/acme/devices/FLK-A1B2C3"


class FakeMqtt:
    def __init__(self):
        self.published = []

    def is_connected(self):
        return True

    def publish(self, topic, payload, **_):
        self.published.append((topic, json.loads(payload)))


@pytest.fixture
def broker(monkeypatch):
    fake = FakeMqtt()
    monkeypatch.setattr(api, "mqtt_client", fake)
    monkeypatch.setattr(api, "API_KEY", "secret")
    monkeypatch.setattr(api, "store", Store(":memory:"), raising=False)
    return fake


@pytest.fixture
def http(broker):
    return TestClient(api.app)


def test_missing_server_key_blocks_requests(http, broker, monkeypatch):
    monkeypatch.setattr(api, "API_KEY", "")
    assert http.post(f"{DEVICE}/cmd", json={"action": "reboot"}).status_code == 401
    assert http.post(f"{DEVICE}/cmd", json={"action": "reboot"}, headers={"X-API-Key": ""}).status_code == 401
    assert broker.published == []


@pytest.mark.parametrize("headers", [{}, {"X-API-Key": "wrong"}, {"X-API-Key": "sécret".encode("latin-1")}])
def test_wrong_key_is_rejected(http, headers):
    assert http.post(f"{DEVICE}/cmd", json={"action": "ping"}, headers=headers).status_code == 401


def test_valid_key_sends_command(http, broker):
    res = http.post(f"{DEVICE}/cmd", json={"action": "ping"}, headers=KEY)
    assert res.status_code == 200
    assert broker.published == [("flk/acme/FLK-A1B2C3/cmd", {"id": res.json()["id"], "action": "ping"})]


@pytest.mark.parametrize("tenant, device", [("+", "FLK-1"), ("acme", "+"), ("acme", "%23"), ("acme", "%2E%2E"), ("%2E", "FLK-1")])
def test_topic_wildcards_are_rejected(http, tenant, device):
    url = f"/api/v1/tenants/{tenant}/devices/{device}/cmd"
    assert http.post(url, json={"action": "ping"}, headers=KEY).status_code == 422


def test_command_result_can_be_fetched(http):
    assert http.get(f"{DEVICE}/acks/42", headers=KEY).status_code == 404
    api.store_message("flk/acme/FLK-A1B2C3/cmd/ack", b'{"id": "42", "ok": true, "detail": "log line"}')
    assert http.get(f"{DEVICE}/acks/42", headers=KEY).json()["detail"] == "log line"
    assert http.get("/api/v1/tenants/other/devices/FLK-A1B2C3/acks/42", headers=KEY).status_code == 404


def test_old_command_results_are_dropped(http):
    for i in range(api.MAX_ACKS_PER_DEVICE + 1):
        api.store_message("flk/acme/FLK-OLD/cmd/ack", json.dumps({"id": str(i)}).encode())
    url = "/api/v1/tenants/acme/devices/FLK-OLD/acks"
    assert http.get(f"{url}/0", headers=KEY).status_code == 404
    assert http.get(f"{url}/1", headers=KEY).status_code == 200


@pytest.mark.parametrize("raw", [b"[1]", b"nope", b'{"id": ["x"]}'])
def test_malformed_messages_are_ignored(raw):
    api.store_message("flk/acme/FLK-BAD/state", raw if raw != b'{"id": ["x"]}' else b"[]")
    api.store_message("flk/acme/FLK-BAD/cmd/ack", raw)
    assert "FLK-BAD" not in api.state_store.get("acme", {})


def test_state_is_listed(http):
    api.store_message("flk/acme/FLK-S/state", b'{"online": true}')
    devices = http.get("/api/v1/tenants/acme/devices", headers=KEY).json()["devices"]
    assert devices["FLK-S"] == {"online": True}


def command(http, **body):
    return http.post(f"{DEVICE}/cmd", json=body, headers=KEY)


def config(http, **body):
    return http.put(f"{DEVICE}/config", json=body, headers=KEY)


def test_every_new_setting_reaches_the_device(http, broker):
    settings = {
        "engine": "chromium", "player_url": "", "resolution": "auto", "display_off_method": "black", "display_ddc": True,
        "volume": 0, "muted": False, "audio_output": "hdmi", "local_volume_keys": True, "osk": "on", "osk_layout": "en",
        "language": "de", "cookie_banner": "reject",
        "save_passwords": False, "av1": "off",
    }  # fmt: skip
    res = config(http, **settings)
    assert res.status_code == 200
    assert broker.published == [("flk/acme/FLK-A1B2C3/config", {**settings, "id": res.json()["id"]})]


@pytest.mark.parametrize(
    "setting",
    [
        {"volume": 101}, {"volume": -1}, {"volume": "40"}, {"volume": True}, {"muted": "false"}, {"player_url": "file:///x"},
        {"player_url": "https://x/a b"}, {"resolution": "big"}, {"rotation": 45}, {"osk": "maybe"}, {"language": "fr"}, {"cookie_banner": True}, {"volumne": 40},
    ],
)  # fmt: skip
def test_invalid_settings_are_rejected(http, broker, setting):
    assert config(http, **setting).status_code == 422
    assert broker.published == []


@pytest.mark.parametrize(
    "body",
    [
        {"action": "set_volume", "value": 0}, {"action": "volume_up"}, {"action": "volume_down", "step": 10}, {"action": "mute"},
        {"action": "restart_browser"}, {"action": "identify", "seconds": 60}, {"action": "update_now", "scope": "browser"},
        {"action": "set_pin", "pin": "0815"}, {"action": "screenshot"},
    ],
)  # fmt: skip
def test_commands_carry_their_parameter(http, broker, body):
    res = command(http, **body)
    assert res.status_code == 200
    assert broker.published == [("flk/acme/FLK-A1B2C3/cmd", {"id": res.json()["id"], **body})]
    assert "0815" not in res.text


@pytest.mark.parametrize(
    "body",
    [
        {"action": "set_volume"}, {"action": "set_volume", "value": 101}, {"action": "volume_up", "step": 0}, {"action": "set_pin"},
        {"action": "set_pin", "pin": "12"}, {"action": "set_pin", "pin": "12ab"}, {"action": "set_pin", "pin": 1234},
        {"action": "mute", "value": 3}, {"action": "identify", "seconds": 0}, {"action": "format_disk"},
    ],
)  # fmt: skip
def test_invalid_commands_are_rejected(http, broker, body):
    res = command(http, **body)
    assert res.status_code == 422
    assert broker.published == []


def picture(device, data, action="screenshot", ok=True):
    ack = {"id": "7", "action": action, "ok": ok, "detail": "", "image": data}
    api.store_message(f"flk/acme/{device}/cmd/ack", json.dumps(ack).encode())
    return f"/api/v1/tenants/acme/devices/{device}"


def test_only_the_latest_screenshot_is_kept(http):
    first, second = (base64.b64encode(b"\xff\xd8\xff" + name).decode() for name in (b"one", b"two"))
    url = picture("FLK-PIC", first)
    picture("FLK-PIC", second)
    res = http.get(f"{url}/screenshot", headers=KEY)
    assert res.content == b"\xff\xd8\xfftwo"
    assert res.headers["content-type"] == "image/jpeg"
    assert res.headers["cache-control"] == "no-store"
    assert res.headers["last-modified"]
    assert "image" not in http.get(f"{url}/acks/7", headers=KEY).json(), "pictures do not pile up in the results"
    assert http.get("/api/v1/tenants/other/devices/FLK-PIC/screenshot", headers=KEY).status_code == 404
    assert http.get(f"{url}/screenshot").status_code == 401


@pytest.mark.parametrize("data", ["%%%", base64.b64encode(b"<html>").decode(), 5, None, "/9j/" + "A" * 1_500_000])
def test_anything_but_a_small_jpeg_is_dropped(http, data):
    url = picture("FLK-BADPIC", data)
    assert http.get(f"{url}/screenshot", headers=KEY).status_code == 404
    assert http.get(f"{url}/acks/7", headers=KEY).json()["ok"] is True


def test_a_device_cannot_fill_the_memory(http):
    huge = {"id": "9", "ok": True, "detail": "x" * 200_000}
    api.store_message("flk/acme/FLK-FULL/cmd/ack", json.dumps(huge).encode())
    api.store_message("flk/acme/FLK-FULL/state", json.dumps({"online": True, "junk": "x" * 200_000}).encode())
    assert http.get("/api/v1/tenants/acme/devices/FLK-FULL/acks/9", headers=KEY).status_code == 404
    assert "FLK-FULL" not in api.state_store["acme"]
