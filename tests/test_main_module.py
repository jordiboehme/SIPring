"""`python -m sipring` starts the server the way the Docker image does."""

import os
import socket
import subprocess
import sys
import time
import urllib.request


def test_server_listens_on_the_configured_port(tmp_path):
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    env = {
        **os.environ,
        "SIPRING_DATA_DIR": str(tmp_path),
        "SIPRING_HOST": "127.0.0.1",
        "SIPRING_PORT": str(port),
    }
    process = subprocess.Popen([sys.executable, "-m", "sipring"], env=env)
    try:
        status = None
        deadline = time.monotonic() + 15
        while status is None and process.poll() is None and time.monotonic() < deadline:
            try:
                url = f"http://127.0.0.1:{port}/health"
                status = urllib.request.urlopen(url, timeout=1).status
            except OSError:
                time.sleep(0.05)
        assert status == 200
    finally:
        process.terminate()
        process.wait(timeout=10)
