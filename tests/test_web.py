"""The part of the API that the website and new devices use."""
import base64
import hashlib
import hmac
import json
import sqlite3

import pytest
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from fastapi.testclient import TestClient
from spake2 import SPAKE2_A

import app as api
from pairing import MAX_WRONG, Pairing, derive
from store import Store

PASSWORD = "correct horse battery"
OWN = {"X-FLK": "1"}
DEVICE = "/api/v1/tenants/default/devices/FLK-A1B2C3"


class FakeMqtt:
    def __init__(self):
        self.published = []

    def is_connected(self):
        return True

    def publish(self, topic, payload, **_):
        self.published.append((topic, json.loads(payload) if payload else None))


class FakeBroker:
    reloads = 0

    def reload(self):
        self.reloads += 1


@pytest.fixture
def mqtt(monkeypatch):
    fake = FakeMqtt()
    for name, value in {"mqtt_client": fake, "store": Store(":memory:"), "broker": FakeBroker(), "pairing": Pairing()}.items():
        monkeypatch.setattr(api, name, value, raising=False)
    monkeypatch.setattr(api, "API_KEY", "")
    for memory in (api.failures, api.state_store, api.ack_store, api.screenshot_store):
        memory.clear()
    api.store.set("ca_cert", "CERT")
    api.open_setup()
    return fake


@pytest.fixture
def visitor(mqtt):
    return TestClient(api.app, base_url="https://testserver", headers=OWN)


@pytest.fixture
def admin(visitor):
    assert visitor.post("/api/v1/setup", json={"password": PASSWORD}).status_code == 200
    return visitor


def stranger():
    return TestClient(api.app, base_url="https://testserver", headers=OWN)


# --- Signing in ---


def test_the_first_visitor_sets_the_password_once(visitor):
    assert visitor.get("/api/v1/session").json() == {"state": "setup"}
    assert visitor.post("/api/v1/setup", json={"password": "too short"}).status_code == 422
    res = visitor.post("/api/v1/setup", json={"password": PASSWORD})
    cookie = res.headers["set-cookie"].lower()
    assert all(part in cookie for part in ("__host-flk=", "httponly", "secure", "samesite=strict", "path=/"))
    assert visitor.get("/api/v1/session").json()["state"] == "open"
    assert stranger().post("/api/v1/setup", json={"password": "another password"}).status_code == 409
    assert stranger().get("/api/v1/session").json()["state"] == "login"


def test_the_password_cannot_be_set_long_after_the_start(visitor, monkeypatch):
    monkeypatch.setattr(api, "setup_until", 0)
    assert visitor.get("/api/v1/session").json() == {"state": "setup_closed"}
    assert visitor.post("/api/v1/setup", json={"password": PASSWORD}).status_code == 403
    assert api.store.get("password") is None


def test_sign_in_and_out(admin):
    other = stranger()
    assert other.get("/api/v1/devices").status_code == 401
    assert other.post("/api/v1/session", json={"password": "wrong"}).status_code == 403
    assert other.post("/api/v1/session", json={"password": PASSWORD}).status_code == 200
    assert other.get("/api/v1/devices").status_code == 200
    token = other.cookies["__Host-flk"]
    assert other.delete("/api/v1/session").status_code == 200
    other.cookies.set("__Host-flk", token)
    assert other.get("/api/v1/devices").status_code == 401, "the old cookie is worthless"


def test_guessing_the_password_is_slowed_down(admin):
    other = stranger()
    codes = [other.post("/api/v1/session", json={"password": f"guess {i}"}).status_code for i in range(api.MAX_FAILURES + 1)]
    assert codes == [403] * api.MAX_FAILURES + [429]
    res = other.post("/api/v1/session", json={"password": PASSWORD})
    assert res.status_code == 429
    assert 0 < int(res.headers["retry-after"]) <= api.LOCK_SECONDS


def test_a_new_password_signs_out_everybody_else(admin):
    other = stranger()
    other.post("/api/v1/session", json={"password": PASSWORD})
    body = {"current": "wrong", "password": "a new long password"}
    assert admin.put("/api/v1/password", json=body).status_code == 403
    assert admin.put("/api/v1/password", json={**body, "current": PASSWORD}).status_code == 200
    assert admin.get("/api/v1/devices").status_code == 200
    assert other.get("/api/v1/devices").status_code == 401


def test_other_websites_cannot_act_through_the_browser(admin):
    foreign = TestClient(api.app, base_url="https://testserver", cookies=dict(admin.cookies))
    assert foreign.get("/api/v1/devices").status_code == 200
    assert foreign.post(f"{DEVICE}/cmd", json={"action": "reboot"}).status_code == 403
    assert foreign.delete("/api/v1/devices/FLK-A1B2C3").status_code == 403
    assert foreign.post("/api/v1/session", json={"password": PASSWORD}).status_code == 403


def test_every_address_but_the_public_ones_needs_a_session(visitor):
    public = {"/", "/health", "/openapi.json", "/api/v1/session", "/api/v1/setup", "/api/v1/pair/start", "/api/v1/pair/finish"}
    api.store.claim(PASSWORD)
    checked = 0
    for route in api.app.routes:
        for method in getattr(route, "methods", None) or ():
            if route.path in public and not (method == "DELETE") or method == "HEAD":
                continue
            path = route.path.format(tenant_id="default", device_id="FLK-1", command_id="1") if "{" in route.path else route.path
            assert visitor.request(method, path, json={}).status_code == 401, (method, path)
            checked += 1
    assert checked >= 13


def test_the_website_may_only_load_its_own_files(visitor):
    res = visitor.get("/")
    assert res.status_code == 200
    assert "default-src 'none'" in res.headers["content-security-policy"]
    assert "frame-ancestors 'none'" in res.headers["content-security-policy"]
    assert visitor.get("/docs").status_code == 404
    assert visitor.get("/web/..%2fapp.py").status_code == 404


def test_large_requests_are_refused(visitor):
    assert visitor.post("/api/v1/session", json={"password": "x" * 70_000}).status_code == 413
    assert visitor.post("/api/v1/session", content=(b"x" for _ in range(3))).status_code == 413, "without a length"


# --- Connecting a device ---


class Device:
    """What app/src/pair.rs does."""

    def __init__(self, http, code, device_id="FLK-A1B2C3"):
        self.http, self.id = http, device_id
        side = SPAKE2_A(code.encode(), idA=b"flk-device", idB=b"flk-server")
        self.first = http.post("/api/v1/pair/start", json={"device_id": device_id, "message": base64.b64encode(side.start()).decode()})
        if self.first.status_code == 200:
            self.key = side.finish(base64.b64decode(self.first.json()["message"]))

    def finish(self):
        proof = hmac.new(derive(self.key, b"device"), self.id.encode(), hashlib.sha256).digest()
        body = {"pairing": self.first.json()["pairing"], "proof": base64.b64encode(proof).decode()}
        return self.http.post("/api/v1/pair/finish", json=body)

    def open(self, res):
        sealed = base64.b64decode(res.json()["sealed"])
        return json.loads(AESGCM(derive(self.key, b"server")).decrypt(bytes(12), sealed, self.id.encode()))


def other_code(code):
    return f"{(int(code) + 1) % 10**6:06}"


def test_a_device_connects_with_the_code(admin):
    code = admin.post("/api/v1/pairing").json()["code"]
    assert len(code) == 6 and code.isdigit()
    device = Device(stranger(), code)
    res = device.finish()
    answer = device.open(res)
    assert (answer["tenant"], answer["name"], answer["ca"], answer["port"]) == ("default", "flk-server", "CERT", 8883)
    assert len(answer["password"]) == 48 and answer["password"] not in res.text
    assert api.broker.reloads == 1
    assert admin.get("/api/v1/pairing").json() == {"code": None, "seconds": 0, "connected": "FLK-A1B2C3"}
    assert [d["id"] for d in admin.get("/api/v1/devices").json()] == ["FLK-A1B2C3"]
    assert Device(stranger(), code).first.status_code == 403, "a code works once"


def test_wrong_codes_end_the_code(admin):
    code = admin.post("/api/v1/pairing").json()["code"]
    for _ in range(MAX_WRONG):
        assert Device(stranger(), other_code(code)).finish().status_code == 403
    assert Device(stranger(), code).first.status_code == 403
    assert admin.get("/api/v1/pairing").json()["code"] is None
    assert admin.get("/api/v1/devices").json() == []


def test_a_proof_cannot_be_used_twice_or_for_another_device(admin):
    code = admin.post("/api/v1/pairing").json()["code"]
    device = Device(stranger(), code)
    device.id = "FLK-FFFFFF"
    assert device.finish().status_code == 403
    device.id = "FLK-A1B2C3"
    assert device.finish().status_code == 403


def test_a_code_expires(admin, monkeypatch):
    code = admin.post("/api/v1/pairing").json()["code"]
    device = Device(stranger(), code)
    monkeypatch.setattr(api.pairing, "_until", 0)
    assert device.finish().status_code == 403
    assert Device(stranger(), code).first.status_code == 403


@pytest.mark.parametrize("device_id", ["flk-server", "FLK-1\ntopic read #", "FLK-", "FLK-1:x", ""])
def test_a_device_cannot_take_a_dangerous_name(admin, device_id):
    code = admin.post("/api/v1/pairing").json()["code"]
    assert Device(stranger(), code, device_id).first.status_code == 422


@pytest.mark.parametrize("message", ["", "%%", base64.b64encode(b"x").decode(), base64.b64encode(b"A" + bytes(32)).decode(), base64.b64encode(b"B" * 33).decode()])
def test_malformed_pairing_messages_are_refused(admin, message):
    admin.post("/api/v1/pairing")
    res = stranger().post("/api/v1/pair/start", json={"device_id": "FLK-1", "message": message})
    assert res.status_code in (403, 422)


# --- Devices ---


@pytest.fixture
def device(admin):
    api.store.add_device("FLK-A1B2C3", "$7$hash")
    return admin


def confirm(message_id=None):
    ack = {"type": "config", "ok": True, **({"id": message_id} if message_id else {})}
    api.store_message("flk/default/FLK-A1B2C3/cmd/ack", json.dumps(ack).encode())


def test_names_and_removal(device, mqtt):
    assert device.patch("/api/v1/devices/FLK-A1B2C3", json={"name": " Entrance "}).status_code == 200
    assert device.get("/api/v1/devices").json()[0]["name"] == "Entrance"
    for name in ("", "  ", "a\nb", "x" * 61):
        assert device.patch("/api/v1/devices/FLK-A1B2C3", json={"name": name}).status_code == 422
    api.store.add_device("FLK-A1B2C3", "$7$other")
    assert device.get("/api/v1/devices").json()[0]["name"] == "Entrance", "connecting again keeps the name"
    assert device.delete("/api/v1/devices/FLK-A1B2C3").status_code == 200
    assert device.get("/api/v1/devices").json() == []
    assert mqtt.published == [("flk/default/FLK-A1B2C3/state", None), ("flk/default/FLK-A1B2C3/config", None)]
    assert device.delete("/api/v1/devices/FLK-A1B2C3").status_code == 404
    assert device.patch("/api/v1/devices/FLK-A1B2C3", json={"name": "x"}).status_code == 404


def test_the_last_state_stays_known_when_a_device_goes_offline(device):
    report = lambda **state: api.store_message("flk/default/FLK-A1B2C3/state", json.dumps(state).encode())
    report(online=False)
    assert device.get("/api/v1/devices").json()[0]["offline_since"] is None, "unknown, it was so before the server started"
    report(online=True, volume=7)
    report(online=False)
    entry = device.get("/api/v1/devices").json()[0]
    assert entry["state"] == {"online": False, "volume": 7}
    assert entry["offline_since"] > 0
    report(online=True)
    entry = device.get("/api/v1/devices").json()[0]
    assert (entry["state"], entry["offline_since"]) == ({"online": True}, None)


def test_only_valid_settings_of_a_device_are_passed_on(device):
    def reported(settings):
        api.store_message("flk/default/FLK-A1B2C3/state", json.dumps({"online": True, "ip": "10.0.0.5", "settings": settings}).encode())
        return device.get("/api/v1/devices").json()[0]["state"]

    good = {
        "player_url": "", "resolution": "auto", "rotation": 90, "volume": 40, "muted": True, "save_passwords": False,
        "schedule": {"dark_start": "22:00", "dark_end": "06:00", "days": []},
    }  # fmt: skip
    assert reported(good) == {"online": True, "ip": "10.0.0.5", "settings": good}
    evil = "x\"><meta http-equiv=refresh content='0;url=https://attacker.example/'>"
    bad = {key: evil for key in api.DeviceConfig.model_fields} | {"schedule": {"dark_start": evil}, evil: True, "volume": None}
    assert reported(bad)["settings"] == {}
    assert reported({**bad, "volume": 7})["settings"] == {"volume": 7}
    assert reported(evil)["settings"] == {}


def test_an_offline_device_gets_everything_it_missed(device, mqtt):
    push = lambda **fields: device.put(f"{DEVICE}/config", json=fields).json()["id"]
    first = push(volume=20)
    second = push(rotation=90)
    assert mqtt.published[-1][1] == {"volume": 20, "rotation": 90, "id": second}
    confirm(first)
    assert device.get("/api/v1/devices").json()[0]["pending"] == {"volume": 20, "rotation": 90}
    confirm(second)
    assert device.get("/api/v1/devices").json()[0]["pending"] == {}
    third = push(muted=True)
    assert mqtt.published[-1][1] == {"muted": True, "id": third}, "what is done is not sent again"
    confirm()
    assert device.get("/api/v1/devices").json()[0]["pending"] == {}, "older devices confirm without the id"


def test_the_backup_restores_devices_but_no_sessions(device, tmp_path):
    res = device.get("/api/v1/backup")
    assert res.headers["cache-control"] == "no-store"
    (tmp_path / "flk.db").write_bytes(res.content)
    copy = Store(tmp_path / "flk.db")
    assert list(copy.devices()) == ["FLK-A1B2C3"]
    assert copy.is_password(PASSWORD) and not copy.is_password("wrong")
    assert copy.get("ca_cert") == "CERT"
    assert sqlite3.connect(tmp_path / "flk.db").execute("SELECT count(*) FROM session").fetchone() == (0,)
    assert device.get("/api/v1/devices").status_code == 200, "the running server is not affected"
