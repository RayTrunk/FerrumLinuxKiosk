"""FLK – Minimal multi-tenant management API bridging HTTPS <-> MQTT."""
from __future__ import annotations

import json
import os
import threading
import uuid
from typing import Any, Literal

import paho.mqtt.client as mqtt
from fastapi import Depends, FastAPI, Header, HTTPException
from pydantic import BaseModel, Field

app = FastAPI(title="FLK – Ferrum Linux Kiosk API", version="0.1.0")

MQTT_HOST = os.getenv("MQTT_HOST", "mosquitto")
MQTT_PORT = int(os.getenv("MQTT_PORT", "1883"))
MQTT_USER = os.getenv("MQTT_ADMIN_USER", "flk-server")
MQTT_PASS = os.getenv("MQTT_ADMIN_PASS", "")
API_KEY = os.getenv("FLK_API_KEY", "")

# In-memory tenant-scoped device state cache: state_store[tenant][device_id] = {...}
state_lock = threading.Lock()
state_store: dict[str, dict[str, dict[str, Any]]] = {}
mqtt_client: mqtt.Client | None = None


def verify_api_key(x_api_key: str = Header(default="")) -> None:
    if API_KEY and x_api_key != API_KEY:
        raise HTTPException(status_code=401, detail="Invalid or missing X-API-Key")


class ScheduleConfig(BaseModel):
    dark_start: str = Field(default="22:00", pattern=r"^\d{2}:\d{2}$")
    dark_end: str = Field(default="06:00", pattern=r"^\d{2}:\d{2}$")
    days: list[int] | None = None  # 0=Mon .. 6=Sun


class DeviceConfig(BaseModel):
    mode: Literal["drm", "wayland-osk"] | None = None
    player_url: str | None = None
    resolution: str | None = None
    rotation: Literal[0, 90, 180, 270] | None = None
    display_power: Literal["on", "off", "schedule"] | None = None
    schedule: ScheduleConfig | None = None
    debug_inspector: bool | None = None


class DeviceCommand(BaseModel):
    action: Literal["reload", "reboot", "display_on", "display_off", "logs", "update_now", "ping"]


@app.on_event("startup")
def startup() -> None:
    global mqtt_client
    client = mqtt.Client(client_id="flk-api-server", protocol=mqtt.MQTTv311)
    if MQTT_USER:
        client.username_pw_set(MQTT_USER, MQTT_PASS)

    def on_connect(cli: mqtt.Client, _ud: Any, _flags: Any, rc: int) -> None:
        if rc == 0:
            cli.subscribe("flk/+/+/state", qos=1)

    def on_message(_cli: mqtt.Client, _ud: Any, msg: mqtt.MQTTMessage) -> None:
        parts = msg.topic.split("/")
        if len(parts) != 4 or parts[0] != "flk" or parts[3] != "state":
            return
        tenant, device_id = parts[1], parts[2]
        try:
            payload = json.loads(msg.payload.decode("utf-8"))
        except Exception:
            return
        with state_lock:
            state_store.setdefault(tenant, {})[device_id] = payload

    client.on_connect = on_connect
    client.on_message = on_message
    try:
        client.connect_async(MQTT_HOST, MQTT_PORT, keepalive=30)
        client.loop_start()
        mqtt_client = client
    except Exception:
        mqtt_client = None


@app.get("/health")
def health() -> dict[str, Any]:
    return {"ok": True, "mqtt_connected": bool(mqtt_client and mqtt_client.is_connected())}


@app.get("/api/v1/tenants/{tenant_id}/devices", dependencies=[Depends(verify_api_key)])
def list_devices(tenant_id: str) -> dict[str, Any]:
    with state_lock:
        devices = dict(state_store.get(tenant_id, {}))
    return {"tenant_id": tenant_id, "count": len(devices), "devices": devices}


@app.put("/api/v1/tenants/{tenant_id}/devices/{device_id}/config", dependencies=[Depends(verify_api_key)])
def push_config(tenant_id: str, device_id: str, cfg: DeviceConfig) -> dict[str, Any]:
    if not mqtt_client or not mqtt_client.is_connected():
        raise HTTPException(status_code=503, detail="MQTT broker unavailable")
    payload = cfg.model_dump(exclude_none=True)
    topic = f"flk/{tenant_id}/{device_id}/config"
    mqtt_client.publish(topic, json.dumps(payload), qos=1, retain=True)
    return {"ok": True, "topic": topic, "config": payload}


@app.post("/api/v1/tenants/{tenant_id}/devices/{device_id}/cmd", dependencies=[Depends(verify_api_key)])
def send_command(tenant_id: str, device_id: str, cmd: DeviceCommand) -> dict[str, Any]:
    if not mqtt_client or not mqtt_client.is_connected():
        raise HTTPException(status_code=503, detail="MQTT broker unavailable")
    req_id = str(uuid.uuid4())
    payload = {"id": req_id, "action": cmd.action}
    topic = f"flk/{tenant_id}/{device_id}/cmd"
    mqtt_client.publish(topic, json.dumps(payload), qos=1)
    return {"ok": True, "id": req_id, "topic": topic}
