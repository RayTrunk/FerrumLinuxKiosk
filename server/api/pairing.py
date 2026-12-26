"""Connects a new device with a code of six digits.

Both sides prove with SPAKE2 that they know the code, without revealing it. Somebody in between can
neither read the credentials nor try more than one code per attempt. So the device does not need to
know the certificate of the server beforehand, it receives the certificate authority here.
"""
from __future__ import annotations

import hashlib
import hmac
import json
import secrets
import threading
import time
from typing import Any, Callable

from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.hazmat.primitives.hashes import SHA256
from cryptography.hazmat.primitives.kdf.hkdf import HKDF
from spake2 import SPAKE2_B
from spake2.spake2 import SPAKEError

CODE_SECONDS = 600
MAX_WRONG = 5
MAX_OPEN = 20


class Refused(Exception):
    pass


def derive(key: bytes, purpose: bytes) -> bytes:
    return HKDF(SHA256(), 32, None, b"flk pairing " + purpose).derive(key)


class Pairing:
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._code: str | None = None
        self._until = 0.0
        self._wrong = 0
        self._open: dict[str, tuple[str, bytes]] = {}
        self.connected: str | None = None

    def new_code(self) -> dict[str, Any]:
        with self._lock:
            self._code = f"{secrets.randbelow(10**6):06}"
            self._until = time.monotonic() + CODE_SECONDS
            self._wrong = 0
            self._open.clear()
            self.connected = None
        return self.status()

    def status(self) -> dict[str, Any]:
        """`connected` names the device that has used the last code."""
        with self._lock:
            left = max(0, round(self._until - time.monotonic())) if self._code else 0
            return {"code": self._code if left else None, "seconds": left, "connected": self.connected}

    def start(self, device_id: str, message: bytes) -> tuple[str, bytes]:
        with self._lock:
            if not self._code or time.monotonic() > self._until:
                raise Refused("The code is not valid any more")
            side = SPAKE2_B(self._code.encode(), idA=b"flk-device", idB=b"flk-server")
            own = side.start()
            try:
                key = side.finish(message)
            except (SPAKEError, ValueError, AssertionError) as error:
                raise Refused("The message is invalid") from error
            pairing_id = secrets.token_urlsafe(16)
            self._open[pairing_id] = (device_id, key)
            while len(self._open) > MAX_OPEN:
                del self._open[next(iter(self._open))]
            return pairing_id, own

    def finish(self, pairing_id: str, proof: bytes, credentials: Callable[[str], dict[str, Any]]) -> bytes:
        with self._lock:
            device_id, key = self._open.pop(pairing_id, ("", b""))
            if not key or not self._code or time.monotonic() > self._until:
                raise Refused("The code is not valid any more")
            expected = hmac.new(derive(key, b"device"), device_id.encode(), hashlib.sha256).digest()
            if not hmac.compare_digest(expected, proof):
                self._wrong += 1
                if self._wrong >= MAX_WRONG:
                    self._code = None
                raise Refused("The code is wrong")
            self._code = None
            self._open.clear()
            answer = json.dumps(credentials(device_id)).encode()
            self.connected = device_id
            # The key is used only once, so the nonce may be constant.
            return AESGCM(derive(key, b"server")).encrypt(bytes(12), answer, device_id.encode())
