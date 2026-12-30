"""FLK: management website and API. Talks to the devices over MQTT."""
from __future__ import annotations

import base64
import binascii
import json
import os
import secrets
import threading
import time
import uuid
from contextlib import asynccontextmanager
from email.utils import formatdate
from pathlib import Path as FilePath
from typing import Annotated, Any, AsyncIterator, Awaitable, Callable, Literal

import paho.mqtt.client as mqtt
from fastapi import Depends, FastAPI, HTTPException, Path, Request, Response
from fastapi.responses import FileResponse, JSONResponse
from fastapi.staticfiles import StaticFiles
from pydantic import BaseModel, ConfigDict, Field, ValidationError, model_validator

from broker import ADMIN, SERVER_NAME, TENANT, Broker, hash_password
from pairing import Pairing, Refused
from store import SESSION_SECONDS, Store

VERSION = "0.7.0"
# The port under which devices reach the broker.
MQTT_PORT = int(os.getenv("FLK_MQTT_PORT", "8883"))
# Optional, for other programs that use the API.
API_KEY = os.getenv("FLK_API_KEY", "")
WEB = FilePath(__file__).parent / "web"
COOKIE = "__Host-flk"
SETUP_SECONDS = 30 * 60
MAX_FAILURES = 5
LOCK_SECONDS = 60
MAX_ACKS_PER_DEVICE = 50
MAX_SCREENSHOT = 1024 * 1024
# Everything but a screenshot is far smaller. A manipulated device must not fill the memory.
MAX_MESSAGE = 64 * 1024
MAX_REQUEST = 64 * 1024

# In-memory caches: state_store[tenant][device_id] = {...}, ack_store[(tenant, device_id)][command_id] = {...},
# screenshot_store[(tenant, device_id)] = (HTTP date, JPEG)
state_lock = threading.Lock()
state_store: dict[str, dict[str, dict[str, Any]]] = {}
ack_store: dict[tuple[str, str], dict[str, dict[str, Any]]] = {}
screenshot_store: dict[tuple[str, str], tuple[str, bytes]] = {}
# When a device went offline, only known if it happened while the server was running.
offline_since: dict[tuple[str, str], float] = {}
mqtt_client: mqtt.Client | None = None
store: Store
broker: Broker
pairing = Pairing()
setup_until = 0.0
# failures[address] = (wrong passwords, time of the last one)
failures: dict[str, tuple[int, float]] = {}

# The ids become MQTT topic levels, so wildcards and separators must stay out.
TopicId = Annotated[str, Path(pattern=r"^[A-Za-z0-9_-][A-Za-z0-9_.-]{0,63}$")]


DeviceId = Annotated[str, Path(pattern=r"^[A-Za-z0-9_-]{1,64}$")]


def signed_in(request: Request) -> bool:
    return store.is_session(request.cookies.get(COOKIE, ""))


def allow_page(request: Request) -> None:
    """Only the own website can set the header, so no other page can act through the browser."""
    if request.method != "GET" and request.headers.get("X-FLK") != "1":
        raise HTTPException(status_code=403, detail="The header X-FLK is missing")


def verify_user(request: Request) -> None:
    if not signed_in(request):
        raise HTTPException(status_code=401, detail="Not signed in")
    allow_page(request)


def verify_access(request: Request) -> None:
    """The website signs in with a password, other programs send a key."""
    key = request.headers.get("X-API-Key")
    if key is None:
        verify_user(request)
    elif not API_KEY or not secrets.compare_digest(key.encode(), API_KEY.encode()):
        raise HTTPException(status_code=401, detail="Invalid X-API-Key")


class ScheduleConfig(BaseModel):
    dark_start: str = Field(default="22:00", pattern=r"^([01]\d|2[0-3]):[0-5]\d$")
    dark_end: str = Field(default="06:00", pattern=r"^([01]\d|2[0-3]):[0-5]\d$")
    days: list[Annotated[int, Field(ge=0, le=6)]] | None = None  # 0=Mon .. 6=Sun


class DeviceConfig(BaseModel):
    """Permanent settings. Devices with older software ignore the ones they do not know."""

    model_config = ConfigDict(extra="forbid")

    engine: Literal["chromium", "cog"] | None = None
    mode: Literal["drm", "wayland-osk"] | None = None
    player_url: str | None = Field(default=None, pattern=r"^(https?://[^\s]+)?$")  # empty: status screen
    resolution: str | None = Field(default=None, pattern=r"^(auto|\d{3,5}x\d{3,5}(@\d{2,3})?)$")
    rotation: Literal[0, 90, 180, 270] | None = None
    display_power: Literal["on", "off", "schedule"] | None = None
    schedule: ScheduleConfig | None = None
    display_off_method: Literal["auto", "signal", "cec", "black"] | None = None
    display_ddc: bool | None = Field(default=None, strict=True)
    volume: int | None = Field(default=None, ge=0, le=100, strict=True)
    muted: bool | None = Field(default=None, strict=True)
    audio_output: Literal["auto", "hdmi", "analog"] | None = None
    local_volume_keys: bool | None = Field(default=None, strict=True)
    osk: Literal["auto", "on", "off"] | None = None
    osk_layout: Literal["en", "de"] | None = None
    language: Literal["en", "de"] | None = None  # of the status screen, the settings screen and the on-screen keyboard
    cookie_banner: Literal["off", "reject", "accept"] | None = None
    save_passwords: bool | None = Field(default=None, strict=True)
    av1: Literal["auto", "on", "off"] | None = None
    debug_inspector: bool | None = None  # only has an effect on devices before version 0.2


# The only parameter of each command, and whether it is required.
PARAMETERS = {
    "set_volume": ("value", True),
    "volume_up": ("step", False),
    "volume_down": ("step", False),
    "identify": ("seconds", False),
    "update_now": ("scope", False),
    "set_pin": ("pin", True),
}


class DeviceCommand(BaseModel):
    """Devices with older software report commands they do not know as "unknown action"."""

    model_config = ConfigDict(extra="forbid")

    action: Literal[
        "reload", "restart_browser", "reboot", "display_on", "display_off", "set_volume", "volume_up", "volume_down",
        "mute", "unmute", "identify", "screenshot", "set_pin", "logs", "history", "update_now", "ping",
    ]  # fmt: skip
    value: int | None = Field(default=None, ge=0, le=100, strict=True)
    step: int | None = Field(default=None, ge=1, le=100, strict=True)
    seconds: int | None = Field(default=None, ge=1, le=600, strict=True)
    scope: Literal["system", "browser"] | None = None
    pin: str | None = Field(default=None, pattern=r"^[0-9]{4,8}$")

    @model_validator(mode="after")
    def check_parameter(self) -> DeviceCommand:
        name, required = PARAMETERS.get(self.action, (None, False))
        given = self.model_dump(exclude={"action"}, exclude_none=True)
        if set(given) - {name}:
            raise ValueError(f"{self.action} does not take {', '.join(sorted(set(given) - {name}))}")
        if required and not given:
            raise ValueError(f"{self.action} needs {name}")
        return self


def read_screenshot(data: Any) -> bytes | None:
    if not isinstance(data, str) or len(data) > MAX_SCREENSHOT * 4 // 3 + 4:
        return None
    try:
        picture = base64.b64decode(data, validate=True)
    except binascii.Error:
        return None
    return picture if picture.startswith(b"\xff\xd8\xff") else None


def valid_settings(data: Any) -> dict[str, Any]:
    """What a device says about its settings, without everything that cannot be a setting."""
    settings: dict[str, Any] = {}
    for key, value in data.items() if isinstance(data, dict) else ():
        try:
            settings |= DeviceConfig.model_validate({key: value}).model_dump(exclude_none=True)
        except ValidationError:
            continue
    return settings


def forget(tenant: str, device_id: str) -> None:
    with state_lock:
        state_store.get(tenant, {}).pop(device_id, None)
        ack_store.pop((tenant, device_id), None)
        screenshot_store.pop((tenant, device_id), None)
        offline_since.pop((tenant, device_id), None)


def store_message(topic: str, raw: bytes) -> None:
    parts = topic.split("/")
    if len(parts) < 4 or parts[0] != "flk":
        return
    tenant, device_id, kind = parts[1], parts[2], "/".join(parts[3:])
    if not raw and kind == "state":
        forget(tenant, device_id)
        return
    try:
        payload = json.loads(raw)
    except ValueError:
        return
    if not isinstance(payload, dict):
        return
    image = payload.pop("image", None)
    if len(raw) - (len(image) if isinstance(image, str) else 0) > MAX_MESSAGE:
        return
    picture = read_screenshot(image)
    if kind == "state" and "settings" in payload:
        payload["settings"] = valid_settings(payload["settings"])
    if kind == "cmd/ack" and payload.get("type") == "config" and tenant == TENANT:
        message_id = payload.get("id")
        store.confirm(device_id, message_id if isinstance(message_id, str) else None)
    with state_lock:
        if kind == "state":
            before = state_store.setdefault(tenant, {}).get(device_id, {})
            if payload.get("online"):
                offline_since.pop((tenant, device_id), None)
            elif before.get("online"):
                offline_since[(tenant, device_id)] = time.time()
            # The farewell of a device says nothing else, the rest is still worth knowing.
            state_store[tenant][device_id] = payload if payload.get("online") else {**before, **payload}
        elif kind == "cmd/ack" and isinstance(payload.get("id"), str):
            if picture and payload.get("action") == "screenshot":
                screenshot_store[(tenant, device_id)] = (formatdate(usegmt=True), picture)
            acks = ack_store.setdefault((tenant, device_id), {})
            acks[payload["id"]] = payload
            while len(acks) > MAX_ACKS_PER_DEVICE:
                del acks[next(iter(acks))]


@asynccontextmanager
async def lifespan(_app: FastAPI) -> AsyncIterator[None]:
    global mqtt_client
    client = mqtt.Client(mqtt.CallbackAPIVersion.VERSION2, client_id="flk-api-server", protocol=mqtt.MQTTv311, transport="unix")
    client.username_pw_set(ADMIN, broker.password)

    def on_connect(cli: mqtt.Client, _ud: Any, _flags: Any, reason: Any, _properties: Any) -> None:
        if reason == 0:
            cli.subscribe([("flk/+/+/state", 1), ("flk/+/+/cmd/ack", 1)])
            # After a restored backup the broker does not know them.
            for device_id, device in store.devices().items():
                if device["pending"]:
                    cli.publish(f"flk/{TENANT}/{device_id}/config", json.dumps(device["pending"]), qos=1, retain=True)

    client.on_connect = on_connect
    client.on_message = lambda _cli, _ud, msg: store_message(msg.topic, msg.payload)
    client.reconnect_delay_set(max_delay=5)
    client.connect_async(broker.socket, 1883, keepalive=30)  # the port has no meaning
    client.loop_start()
    mqtt_client = client
    yield
    client.disconnect()
    client.loop_stop()


app = FastAPI(title="FLK", version=VERSION, lifespan=lifespan, docs_url=None, redoc_url=None)
HEADERS = {
    "Content-Security-Policy": "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self'; "
    "connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
    "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "no-referrer",
}


@app.middleware("http")
async def protect(request: Request, proceed: Callable[[Request], Awaitable[Response]]) -> Response:
    # Anybody can send requests, so they must not fill the memory either.
    length = request.headers.get("Content-Length", "0")
    if "Transfer-Encoding" in request.headers or not length.isdecimal() or int(length) > MAX_REQUEST:
        response: Response = JSONResponse({"detail": "The request is too large or has no length"}, 413)
    else:
        response = await proceed(request)
    response.headers.update(HEADERS)
    response.headers.setdefault("Cache-Control", "no-cache")
    return response


@app.get("/health")
def health() -> dict[str, Any]:
    return {"ok": True, "mqtt_connected": bool(mqtt_client and mqtt_client.is_connected())}


@app.get("/api/v1/tenants/{tenant_id}/devices", dependencies=[Depends(verify_access)])
def list_devices(tenant_id: TopicId) -> dict[str, Any]:
    with state_lock:
        devices = dict(state_store.get(tenant_id, {}))
    return {"tenant_id": tenant_id, "count": len(devices), "devices": devices}


@app.put("/api/v1/tenants/{tenant_id}/devices/{device_id}/config", dependencies=[Depends(verify_access)])
def push_config(tenant_id: TopicId, device_id: TopicId, cfg: DeviceConfig) -> dict[str, Any]:
    if not mqtt_client or not mqtt_client.is_connected():
        raise HTTPException(status_code=503, detail="MQTT broker unavailable")
    payload = cfg.model_dump(exclude_none=True)
    req_id = str(uuid.uuid4())
    known = tenant_id == TENANT
    message = store.add_pending(device_id, payload, req_id) if known else {**payload, "id": req_id}
    topic = f"flk/{tenant_id}/{device_id}/config"
    mqtt_client.publish(topic, json.dumps(message), qos=1, retain=True)
    return {"ok": True, "id": req_id, "topic": topic, "config": payload}


@app.post("/api/v1/tenants/{tenant_id}/devices/{device_id}/cmd", dependencies=[Depends(verify_access)])
def send_command(tenant_id: TopicId, device_id: TopicId, cmd: DeviceCommand) -> dict[str, Any]:
    if not mqtt_client or not mqtt_client.is_connected():
        raise HTTPException(status_code=503, detail="MQTT broker unavailable")
    req_id = str(uuid.uuid4())
    payload = {"id": req_id, **cmd.model_dump(exclude_none=True)}
    topic = f"flk/{tenant_id}/{device_id}/cmd"
    mqtt_client.publish(topic, json.dumps(payload), qos=1)
    return {"ok": True, "id": req_id, "topic": topic}


@app.get("/api/v1/tenants/{tenant_id}/devices/{device_id}/acks/{command_id}", dependencies=[Depends(verify_access)])
def get_ack(tenant_id: TopicId, device_id: TopicId, command_id: str) -> dict[str, Any]:
    with state_lock:
        ack = ack_store.get((tenant_id, device_id), {}).get(command_id)
    if ack is None:
        raise HTTPException(status_code=404, detail="No result for this command yet")
    return ack


@app.get("/api/v1/tenants/{tenant_id}/devices/{device_id}/screenshot", dependencies=[Depends(verify_access)])
def get_screenshot(tenant_id: TopicId, device_id: TopicId) -> Response:
    """The latest picture, which the command `screenshot` has requested."""
    with state_lock:
        stored = screenshot_store.get((tenant_id, device_id))
    if stored is None:
        raise HTTPException(status_code=404, detail="No screenshot yet, send the command screenshot first")
    taken, picture = stored
    return Response(picture, media_type="image/jpeg", headers={"Last-Modified": taken, "Cache-Control": "no-store"})


# --- Website -----------------------------------------------------------------------------------


class Secret(BaseModel):
    password: str = Field(max_length=200)


class NewPassword(BaseModel):
    password: str = Field(min_length=12, max_length=200)


class PasswordChange(NewPassword):
    current: str = Field(max_length=200)


class Name(BaseModel):
    name: str = Field(min_length=1, max_length=60, pattern=r"^[^\x00-\x1f\x7f]*\S[^\x00-\x1f\x7f]*$")


class PairStart(BaseModel):
    device_id: str = Field(pattern=r"^FLK-[A-Za-z0-9-]{1,40}$")
    message: str = Field(max_length=100)


class PairFinish(BaseModel):
    pairing: str = Field(max_length=100)
    proof: str = Field(max_length=100)


def open_setup() -> None:
    """Whoever comes first sets the password, so this is possible only for a while after a start."""
    global setup_until
    setup_until = time.monotonic() + SETUP_SECONDS


def unbase64(text: str) -> bytes:
    try:
        return base64.b64decode(text, validate=True)
    except ValueError as error:
        raise HTTPException(status_code=422, detail="Invalid Base64") from error


def sign_in(response: Response) -> dict[str, Any]:
    response.set_cookie(COOKIE, store.open_session(), max_age=SESSION_SECONDS, path="/", secure=True, httponly=True, samesite="strict")
    return {"ok": True}


def check_password(request: Request, password: str) -> None:
    address = request.client.host if request.client else ""
    with state_lock:
        count, last = failures.get(address, (0, 0.0))
        left = LOCK_SECONDS - (time.monotonic() - last)
        if count >= MAX_FAILURES and left > 0:
            raise HTTPException(status_code=429, detail="Too many wrong passwords", headers={"Retry-After": str(int(left) + 1)})
        if left <= 0:
            count = 0
        # Counted before the slow check, otherwise parallel requests would get more attempts.
        failures[address] = (count + 1, time.monotonic())
        while len(failures) > 1000:
            del failures[next(iter(failures))]
    if not store.is_password(password):
        raise HTTPException(status_code=403, detail="Wrong password")
    with state_lock:
        failures.pop(address, None)


@app.get("/api/v1/session")
def session_status(request: Request) -> dict[str, Any]:
    if store.get("password") is None:
        return {"state": "setup" if time.monotonic() < setup_until else "setup_closed"}
    return {"state": "open" if signed_in(request) else "login", "version": VERSION}


@app.post("/api/v1/setup", dependencies=[Depends(allow_page)])
def set_first_password(body: NewPassword, response: Response) -> dict[str, Any]:
    if store.get("password") is None and time.monotonic() >= setup_until:
        raise HTTPException(status_code=403, detail="Restart the server to set the password")
    if not store.claim(body.password):
        raise HTTPException(status_code=409, detail="The password is already set")
    return sign_in(response)


@app.post("/api/v1/session", dependencies=[Depends(allow_page)])
def login(body: Secret, request: Request, response: Response) -> dict[str, Any]:
    check_password(request, body.password)
    return sign_in(response)


@app.delete("/api/v1/session", dependencies=[Depends(verify_user)])
def logout(request: Request, response: Response) -> dict[str, Any]:
    store.close_session(request.cookies.get(COOKIE, ""))
    response.delete_cookie(COOKIE, path="/", secure=True, httponly=True, samesite="strict")
    return {"ok": True}


@app.put("/api/v1/password", dependencies=[Depends(verify_user)])
def change_password(body: PasswordChange, request: Request, response: Response) -> dict[str, Any]:
    check_password(request, body.current)
    store.set_password(body.password)
    return sign_in(response)


@app.get("/api/v1/backup", dependencies=[Depends(verify_user)])
def backup() -> Response:
    name = time.strftime("flk-%Y-%m-%d.db")
    headers = {"Content-Disposition": f'attachment; filename="{name}"', "Cache-Control": "no-store"}
    return Response(store.backup(), media_type="application/octet-stream", headers=headers)


@app.get("/api/v1/devices", dependencies=[Depends(verify_access)])
def known_devices() -> list[dict[str, Any]]:
    """The devices that have been added, also those that have never been online."""
    devices = store.devices()
    with state_lock:
        states = dict(state_store.get(TENANT, {}))
        since = {device_id: at for (tenant, device_id), at in offline_since.items() if tenant == TENANT}
        pictures = {device_id: taken for (tenant, device_id), (taken, _) in screenshot_store.items() if tenant == TENANT}
    return [
        {
            "id": device_id,
            "name": device["name"],
            "pending": {k: v for k, v in device["pending"].items() if k != "id"},
            "picture": pictures.get(device_id),
            "offline_since": since.get(device_id),
            "state": states.get(device_id),
        }
        for device_id, device in devices.items()
    ]


@app.patch("/api/v1/devices/{device_id}", dependencies=[Depends(verify_access)])
def rename_device(device_id: DeviceId, body: Name) -> dict[str, Any]:
    if not store.rename_device(device_id, body.name.strip()):
        raise HTTPException(status_code=404, detail="Unknown device")
    return {"ok": True}


@app.delete("/api/v1/devices/{device_id}", dependencies=[Depends(verify_access)])
def remove_device(device_id: DeviceId) -> dict[str, Any]:
    if not store.remove_device(device_id):
        raise HTTPException(status_code=404, detail="Unknown device")
    broker.reload()
    if mqtt_client:
        for topic in ("state", "config"):
            mqtt_client.publish(f"flk/{TENANT}/{device_id}/{topic}", b"", qos=1, retain=True)
    forget(TENANT, device_id)
    return {"ok": True}


@app.post("/api/v1/pairing", dependencies=[Depends(verify_access)])
def new_pairing_code() -> dict[str, Any]:
    return pairing.new_code()


@app.get("/api/v1/pairing", dependencies=[Depends(verify_access)])
def pairing_status() -> dict[str, Any]:
    return pairing.status()


def credentials(device_id: str) -> dict[str, Any]:
    password = secrets.token_hex(24)
    store.add_device(device_id, hash_password(password))
    broker.reload()
    return {"tenant": TENANT, "port": MQTT_PORT, "name": SERVER_NAME, "password": password, "ca": store.get("ca_cert")}


@app.post("/api/v1/pair/start")
def start_pairing(body: PairStart) -> dict[str, Any]:
    """Called by the device, which has nothing but the code. See pairing.py."""
    try:
        pairing_id, message = pairing.start(body.device_id, unbase64(body.message))
    except Refused as error:
        raise HTTPException(status_code=403, detail=str(error)) from error
    return {"pairing": pairing_id, "message": base64.b64encode(message).decode()}


@app.post("/api/v1/pair/finish")
def finish_pairing(body: PairFinish) -> dict[str, Any]:
    try:
        sealed = pairing.finish(body.pairing, unbase64(body.proof), credentials)
    except Refused as error:
        raise HTTPException(status_code=403, detail=str(error)) from error
    return {"sealed": base64.b64encode(sealed).decode()}


@app.get("/", include_in_schema=False)
def website() -> FileResponse:
    return FileResponse(WEB / "index.html")


app.mount("/web", StaticFiles(directory=WEB), name="web")
