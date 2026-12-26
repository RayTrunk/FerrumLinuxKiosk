"""Everything the server has to remember, in one SQLite file. Copying this file is a full backup."""
from __future__ import annotations

import hashlib
import json
import secrets
import sqlite3
import threading
import time
from pathlib import Path
from typing import Any

SESSION_SECONDS = 30 * 24 * 3600
SCHEMA = """
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS device (id TEXT PRIMARY KEY, name TEXT NOT NULL, password TEXT NOT NULL, pending TEXT NOT NULL DEFAULT '{}');
CREATE TABLE IF NOT EXISTS session (token TEXT PRIMARY KEY, expires REAL NOT NULL);
"""


def _digest(token: str) -> str:
    return hashlib.sha256(token.encode()).hexdigest()


def _scrypt(password: str, salt: bytes) -> str:
    return hashlib.scrypt(password.encode(), salt=salt, n=2**15, r=8, p=1, maxmem=2**26).hex()


class Store:
    def __init__(self, path: Path | str) -> None:
        self._lock = threading.Lock()
        self._db = sqlite3.connect(path, check_same_thread=False, isolation_level=None)
        self._db.executescript(SCHEMA)

    def _run(self, sql: str, *values: Any) -> list[tuple[Any, ...]]:
        with self._lock:
            return self._db.execute(sql, values).fetchall()

    def get(self, key: str) -> str | None:
        rows = self._run("SELECT value FROM meta WHERE key = ?", key)
        return rows[0][0] if rows else None

    def set(self, key: str, value: str) -> None:
        self._run("INSERT INTO meta VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", key, value)

    def claim(self, password: str) -> bool:
        """Sets the first password. False if there is one already."""
        salt = secrets.token_bytes(16)
        value = f"{salt.hex()}${_scrypt(password, salt)}"
        return bool(self._run("INSERT INTO meta VALUES ('password', ?) ON CONFLICT DO NOTHING RETURNING key", value))

    def set_password(self, password: str) -> None:
        """Also signs out everybody."""
        salt = secrets.token_bytes(16)
        self.set("password", f"{salt.hex()}${_scrypt(password, salt)}")
        self._run("DELETE FROM session")

    def is_password(self, password: str) -> bool:
        salt, _, expected = (self.get("password") or "").partition("$")
        return bool(expected) and secrets.compare_digest(_scrypt(password, bytes.fromhex(salt)), expected)

    def open_session(self) -> str:
        token = secrets.token_urlsafe(32)
        self._run("DELETE FROM session WHERE expires < ?", time.time())
        self._run("INSERT INTO session VALUES (?, ?)", _digest(token), time.time() + SESSION_SECONDS)
        return token

    def is_session(self, token: str) -> bool:
        return bool(self._run("SELECT 1 FROM session WHERE token = ? AND expires > ?", _digest(token), time.time()))

    def close_session(self, token: str) -> None:
        self._run("DELETE FROM session WHERE token = ?", _digest(token))

    def devices(self) -> dict[str, dict[str, Any]]:
        rows = self._run("SELECT id, name, password, pending FROM device ORDER BY name COLLATE NOCASE, id")
        return {id_: {"name": name, "password": password, "pending": json.loads(pending)} for id_, name, password, pending in rows}

    def add_device(self, device_id: str, password: str) -> None:
        """A device that is connected again keeps its name."""
        sql = "INSERT INTO device (id, name, password) VALUES (?, ?, ?) ON CONFLICT (id) DO UPDATE SET password = excluded.password, pending = '{}'"
        self._run(sql, device_id, device_id, password)

    def rename_device(self, device_id: str, name: str) -> bool:
        return bool(self._run("UPDATE device SET name = ? WHERE id = ? RETURNING id", name, device_id))

    def remove_device(self, device_id: str) -> bool:
        return bool(self._run("DELETE FROM device WHERE id = ? RETURNING id", device_id))

    def add_pending(self, device_id: str, fields: dict[str, Any], message_id: str) -> dict[str, Any]:
        """The broker keeps only the last message for a device that is offline, so it has to contain
        everything that the device has not confirmed yet."""
        with self._lock:
            row = self._db.execute("SELECT pending FROM device WHERE id = ?", (device_id,)).fetchone()
            message = {**(json.loads(row[0]) if row else {}), **fields, "id": message_id}
            self._db.execute("UPDATE device SET pending = ? WHERE id = ?", (json.dumps(message), device_id))
        return message

    def confirm(self, device_id: str, message_id: str | None) -> None:
        """Devices before version 0.3 do not say which message they confirm."""
        sql = "UPDATE device SET pending = '{}' WHERE id = ?1 AND (?2 IS NULL OR json_extract(pending, '$.id') = ?2)"
        self._run(sql, device_id, message_id)

    def backup(self) -> bytes:
        with self._lock:
            copy = sqlite3.connect(":memory:")
            self._db.backup(copy)
        copy.execute("DELETE FROM session")
        copy.commit()
        return copy.serialize()
