"""Starts the broker and the website."""
from __future__ import annotations

import contextlib
import datetime
import os
import signal
import sys
import threading
from pathlib import Path
from typing import Iterator

import uvicorn

import app as api
from broker import Broker, issue, write_private
from store import Store

DATA = Path(os.getenv("FLK_DATA", "/data"))
RUN = Path(os.getenv("FLK_RUN", "/tmp/flk"))


class Server(uvicorn.Server):
    @contextlib.contextmanager
    def capture_signals(self) -> Iterator[None]:
        """Uvicorn would end the process with the signal before the broker has saved its messages."""
        for number in (signal.SIGTERM, signal.SIGINT):
            signal.signal(number, self.handle_exit)
        yield


def main() -> int:
    os.umask(0o077)
    DATA.mkdir(parents=True, exist_ok=True)
    api.store = Store(DATA / "flk.db")
    api.broker = Broker(api.store, RUN, DATA / "mosquitto", api.MQTT_PORT)
    api.broker.start()
    api.open_setup()

    options = {}
    if os.getenv("FLK_WEB_TLS", "true") != "false":
        names = ["localhost", "127.0.0.1", *os.getenv("FLK_HOST", "").replace(",", " ").split()]
        # Some browsers refuse certificates that are valid for more than 825 days.
        yesterday = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=1)
        cert, key = issue(api.store, names, yesterday, 800)
        write_private(RUN / "web.crt", cert)
        write_private(RUN / "web.key", key)
        options = {"ssl_certfile": str(RUN / "web.crt"), "ssl_keyfile": str(RUN / "web.key")}
    address = os.getenv("FLK_WEB_ADDRESS", "0.0.0.0")
    port = int(os.getenv("FLK_WEB_PORT", "8443"))
    config = uvicorn.Config(
        api.app, host=address, port=port, access_log=False, server_header=False, timeout_graceful_shutdown=5, **options
    )
    server = Server(config)

    def watch() -> None:
        api.broker.process.wait()
        server.should_exit = True

    threading.Thread(target=watch, daemon=True).start()
    server.run()
    # Docker starts the container again.
    failed = api.broker.process.poll() is not None
    api.broker.stop()
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
