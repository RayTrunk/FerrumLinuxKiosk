"""FLK – Minimal multi-tenant management API bridging HTTPS <-> MQTT."""
from __future__ import annotations

import json
import os
import secrets
import threading
import uuid
from contextlib import asynccontextmanager
from typing import Annotated, Any, AsyncIterator, Literal

import paho.mqtt.client as mqtt
from fastapi import Depends, FastAPI, Header, HTTPException, Path
from pydantic import BaseModel, Field

MQTT_HOST = os.getenv("MQTT_HOST", "mosquitto")
MQTT_PORT = int(os.getenv("MQTT_PORT", "1883"))
MQTT_USER = os.getenv("MQTT_ADMIN_USER", "flk-server")
MQTT_PASS = os.getenv("MQTT_ADMIN_PASS", "")
API_KEY = os.getenv("FLK_API_KEY", "")
MAX_ACKS_PER_DEVICE = 50

# In-memory caches: state_store[tenant][device_id] = {...}, ack_store[(tenant, device_id)][command_id] = {...}
state_lock = threading.Lock()
state_store: dict[str, dict[str, dict[str, Any]]] = {}
ack_store: dict[tuple[str, str], dict[str, dict[str, Any]]] = {}
mqtt_client: mqtt.Client | None = None

# The ids become MQTT topic levels, so wildcards and separators must stay out.
TopicId = Annotated[str, Path(pattern=r"^[A-Za-z0-9_.-]{1,64}$")]


def verify_api_key(x_api_key: str = Header(default="")) -> None:
    if not API_KEY:
        raise HTTPException(status_code=503, detail="FLK_API_KEY is not configured on the server")
    if not secrets.compare_digest(x_api_key.encode(), API_KEY.encode()):
        raise HTTPException(status_code=401, detail="Invalid or missing X-API-Key")


class ScheduleConfig(BaseModel):
    dark_start: str = Field(default="22:00", pattern=r"^([01]\d|2[0-3]):[0-5]\d$")
    dark_end: str = Field(default="06:00", pattern=r"^([01]\d|2[0-3]):[0-5]\d$")
    days: list[Annotated[int, Field(ge=0, le=6)]] | None = None  # 0=Mon .. 6=Sun


class DeviceConfig(BaseModel):
    mode: Literal["drm", "wayland-osk"] | None = None
    player_url: str | None = Field(default=None, pattern=r"^https?://[^\s]+$")
    resolution: str | None = Field(default=None, pattern=r"^\d{3,5}x\d{3,5}(@\d{2,3})?$")
    rotation: Literal[0, 90, 180, 270] | None = None
    display_power: Literal["on", "off", "schedule"] | None = None
    schedule: ScheduleConfig | None = None
    debug_inspector: bool | None = None


class DeviceCommand(BaseModel):
    action: Literal["reload", "reboot", "display_on", "display_off", "logs", "update_now", "ping"]


def store_message(topic: str, raw: bytes) -> None:
    parts = topic.split("/")
    if len(parts) < 4 or parts[0] != "flk":
        return
    tenant, device_id, kind = parts[1], parts[2], "/".join(parts[3:])
    try:
        payload = json.loads(raw)
    except ValueError:
        return
    if not isinstance(payload, dict):
        return
    with state_lock:
        if kind == "state":
            state_store.setdefault(tenant, {})[device_id] = payload
        elif kind == "cmd/ack" and isinstance(payload.get("id"), str):
            acks = ack_store.setdefault((tenant, device_id), {})
            acks[payload["id"]] = payload
            while len(acks) > MAX_ACKS_PER_DEVICE:
                del acks[next(iter(acks))]


@asynccontextmanager
async def lifespan(_app: FastAPI) -> AsyncIterator[None]:
    global mqtt_client
    client = mqtt.Client(client_id="flk-api-server", protocol=mqtt.MQTTv311)
    if MQTT_USER:
        client.username_pw_set(MQTT_USER, MQTT_PASS)

    def on_connect(cli: mqtt.Client, _ud: Any, _flags: Any, rc: int) -> None:
        if rc == 0:
            cli.subscribe([("flk/+/+/state", 1), ("flk/+/+/cmd/ack", 1)])

    client.on_connect = on_connect
    client.on_message = lambda _cli, _ud, msg: store_message(msg.topic, msg.payload)
    client.connect_async(MQTT_HOST, MQTT_PORT, keepalive=30)
    client.loop_start()
    mqtt_client = client
    yield
    client.disconnect()
    client.loop_stop()


app = FastAPI(title="FLK – Ferrum Linux Kiosk API", version="0.1.0", lifespan=lifespan)


@app.get("/health")
def health() -> dict[str, Any]:
    return {"ok": True, "mqtt_connected": bool(mqtt_client and mqtt_client.is_connected())}


@app.get("/api/v1/tenants/{tenant_id}/devices", dependencies=[Depends(verify_api_key)])
def list_devices(tenant_id: TopicId) -> dict[str, Any]:
    with state_lock:
        devices = dict(state_store.get(tenant_id, {}))
    return {"tenant_id": tenant_id, "count": len(devices), "devices": devices}


@app.put("/api/v1/tenants/{tenant_id}/devices/{device_id}/config", dependencies=[Depends(verify_api_key)])
def push_config(tenant_id: TopicId, device_id: TopicId, cfg: DeviceConfig) -> dict[str, Any]:
    if not mqtt_client or not mqtt_client.is_connected():
        raise HTTPException(status_code=503, detail="MQTT broker unavailable")
    payload = cfg.model_dump(exclude_none=True)
    topic = f"flk/{tenant_id}/{device_id}/config"
    mqtt_client.publish(topic, json.dumps(payload), qos=1, retain=True)
    return {"ok": True, "topic": topic, "config": payload}


@app.post("/api/v1/tenants/{tenant_id}/devices/{device_id}/cmd", dependencies=[Depends(verify_api_key)])
def send_command(tenant_id: TopicId, device_id: TopicId, cmd: DeviceCommand) -> dict[str, Any]:
    if not mqtt_client or not mqtt_client.is_connected():
        raise HTTPException(status_code=503, detail="MQTT broker unavailable")
    req_id = str(uuid.uuid4())
    payload = {"id": req_id, "action": cmd.action}
    topic = f"flk/{tenant_id}/{device_id}/cmd"
    mqtt_client.publish(topic, json.dumps(payload), qos=1)
    return {"ok": True, "id": req_id, "topic": topic}


@app.get("/api/v1/tenants/{tenant_id}/devices/{device_id}/acks/{command_id}", dependencies=[Depends(verify_api_key)])
def get_ack(tenant_id: TopicId, device_id: TopicId, command_id: str) -> dict[str, Any]:
    with state_lock:
        ack = ack_store.get((tenant_id, device_id), {}).get(command_id)
    if ack is None:
        raise HTTPException(status_code=404, detail="No result for this command yet")
    return ack
