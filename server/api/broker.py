"""Runs Mosquitto next to the API and gives every device its own access."""
from __future__ import annotations

import base64
import datetime
import hashlib
import ipaddress
import os
import pwd
import secrets
import signal
import subprocess
from pathlib import Path

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import NameOID

from store import Store

TENANT = "default"
# Devices check this name instead of the address, which may change.
SERVER_NAME = "flk-server"
ADMIN = "flk-server"
# Also valid for devices whose clock has lost the time.
START = datetime.datetime(2024, 1, 1, tzinfo=datetime.timezone.utc)
CONFIG = """user {user}
persistence true
persistence_location {data}/
log_dest stdout
log_type error
log_type warning
# The largest regular message is a screenshot with about 700 KB.
max_packet_size 1048576
allow_anonymous false
password_file {run}/passwd
acl_file {run}/acl

listener {port} {address}
certfile {run}/server.crt
keyfile {run}/server.key
tls_version tlsv1.2

# Only for the API next to it.
listener 0 {run}/mqtt.sock
"""


def hash_password(password: str) -> str:
    """In the format of mosquitto_passwd. The passwords are random, so few rounds are enough."""
    salt = secrets.token_bytes(12)
    digest = hashlib.pbkdf2_hmac("sha512", password.encode(), salt, 101)
    return f"$7$101${base64.b64encode(salt).decode()}${base64.b64encode(digest).decode()}"


def _pem(key: ec.EllipticCurvePrivateKey) -> str:
    form = serialization.PrivateFormat.PKCS8
    return key.private_bytes(serialization.Encoding.PEM, form, serialization.NoEncryption()).decode()


def _name(text: str) -> x509.Name:
    return x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, text)])


def _usage(**allowed: bool) -> x509.KeyUsage:
    names = ("digital_signature", "content_commitment", "key_encipherment", "data_encipherment", "key_agreement",
             "key_cert_sign", "crl_sign", "encipher_only", "decipher_only")  # fmt: skip
    return x509.KeyUsage(**{name: allowed.get(name, False) for name in names})


def authority(store: Store) -> tuple[x509.Certificate, ec.EllipticCurvePrivateKey]:
    """The certificate authority of this server, created on the first start."""
    if not (store.get("ca_key") and store.get("ca_cert")):
        key = ec.generate_private_key(ec.SECP256R1())
        name = _name("FLK " + secrets.token_hex(4))
        cert = (
            x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(START).not_valid_after(START + datetime.timedelta(days=365 * 40))
            .add_extension(x509.BasicConstraints(ca=True, path_length=0), critical=True)
            .add_extension(_usage(key_cert_sign=True, crl_sign=True), critical=True)
            .add_extension(x509.SubjectKeyIdentifier.from_public_key(key.public_key()), critical=False)
            .sign(key, hashes.SHA256())
        )  # fmt: skip
        store.set("ca_key", _pem(key))
        store.set("ca_cert", cert.public_bytes(serialization.Encoding.PEM).decode())
    key = serialization.load_pem_private_key(store.get("ca_key").encode(), None)
    return x509.load_pem_x509_certificate(store.get("ca_cert").encode()), key


def issue(store: Store, names: list[str], start: datetime.datetime, days: int) -> tuple[str, str]:
    """A new certificate and its key."""
    ca, ca_key = authority(store)
    key = ec.generate_private_key(ec.SECP256R1())
    alternatives: list[x509.GeneralName] = []
    for name in names:
        try:
            alternatives.append(x509.IPAddress(ipaddress.ip_address(name)))
        except ValueError:
            alternatives.append(x509.DNSName(name))
    cert = (
        x509.CertificateBuilder().subject_name(_name(names[0])).issuer_name(ca.subject).public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(start).not_valid_after(start + datetime.timedelta(days=days))
        .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
        .add_extension(_usage(digital_signature=True), critical=True)
        .add_extension(x509.ExtendedKeyUsage([x509.oid.ExtendedKeyUsageOID.SERVER_AUTH]), critical=False)
        .add_extension(x509.SubjectAlternativeName(alternatives), critical=False)
        .add_extension(x509.AuthorityKeyIdentifier.from_issuer_public_key(ca_key.public_key()), critical=False)
        .sign(ca_key, hashes.SHA256())
    )  # fmt: skip
    return cert.public_bytes(serialization.Encoding.PEM).decode(), _pem(key)


def write_private(path: Path, text: str) -> None:
    temporary = path.with_suffix(".new")
    temporary.unlink(missing_ok=True)
    with os.fdopen(os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as file:
        file.write(text)
    temporary.replace(path)


class Broker:
    def __init__(self, store: Store, run: Path, data: Path, port: int) -> None:
        self.store, self.run, self.data, self.port = store, run, data, port
        self.socket = str(run / "mqtt.sock")
        self.password = secrets.token_hex(24)
        self._admin = hash_password(self.password)
        self.process: subprocess.Popen[bytes] | None = None

    def write_access(self) -> None:
        users = [f"{ADMIN}:{self._admin}"]
        rules = [f"user {ADMIN}\ntopic readwrite flk/#\n"]
        for device_id, device in self.store.devices().items():
            users.append(f"{device_id}:{device['password']}")
            base = f"flk/{TENANT}/{device_id}"
            rules.append(f"user {device_id}\ntopic write {base}/state\ntopic write {base}/cmd/ack\ntopic read {base}/config\ntopic read {base}/cmd\n")
        write_private(self.run / "passwd", "\n".join(users) + "\n")
        write_private(self.run / "acl", "\n".join(rules))

    def start(self) -> None:
        self.run.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.data.mkdir(mode=0o700, parents=True, exist_ok=True)
        cert, key = issue(self.store, [SERVER_NAME], START, 365 * 40)
        Path(self.socket).unlink(missing_ok=True)
        write_private(self.run / "server.crt", cert)
        write_private(self.run / "server.key", key)
        write_private(self.run / "mosquitto.conf", CONFIG.format(user=pwd.getpwuid(os.getuid()).pw_name, run=self.run, data=self.data, port=self.port, address=os.getenv("FLK_MQTT_ADDRESS", "")))
        self.write_access()
        self.process = subprocess.Popen(["mosquitto", "-c", str(self.run / "mosquitto.conf")])

    def reload(self) -> None:
        """Applies the access rules. Devices that have been removed are disconnected."""
        self.write_access()
        if self.process:
            self.process.send_signal(signal.SIGHUP)

    def stop(self) -> None:
        if self.process and self.process.poll() is None:
            self.process.terminate()
            self.process.wait(10)
