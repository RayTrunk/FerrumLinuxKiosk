"""For Docker: fails if the website or the broker does not answer."""
import json
import os
import ssl
import sys
import urllib.request

scheme = "http" if os.getenv("FLK_WEB_TLS") == "false" else "https"
url = f"{scheme}://127.0.0.1:{os.getenv('FLK_WEB_PORT', '8443')}/health"
# The certificate is the own one, and the request does not leave the container.
context = ssl._create_unverified_context() if scheme == "https" else None
with urllib.request.urlopen(url, timeout=4, context=context) as answer:
    sys.exit(0 if json.load(answer)["mqtt_connected"] else 1)
