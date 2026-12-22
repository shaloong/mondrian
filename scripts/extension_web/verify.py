"""Check a fixed sandboxed HTML panel in a real engine. No extension packages."""
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent
CHECKS = {"wide", "narrow", "isolated", "storageDenied", "blocked",
          "unknownDenied", "accepted", "replayDenied"}


class Fixture(BaseHTTPRequestHandler):
    timeout = 2

    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path != self.server.route:
            return self.send_error(404)
        html = (ROOT / "panel.html").read_bytes()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(html)))
        self.end_headers()
        self.wfile.write(html)

    def do_POST(self):
        length = self.headers.get("Content-Length", "")
        if self.path != self.server.route or not length.isdecimal() or not 0 < int(length) <= 1024:
            return self.send_error(400)
        self.server.result = json.loads(self.rfile.read(int(length)))
        self.send_response(204)
        self.end_headers()


def command(profile, url):
    if sys.platform == "darwin":
        binary = Path(profile) / "panel"
        subprocess.run(["xcrun", "swiftc", str(ROOT / "panel.swift"), "-o", str(binary)],
                       check=True, timeout=120)
        return [str(binary), url]
    if sys.platform == "win32":
        shell = os.environ["MONDRIAN_TEST_CHROMIUM"]
        return [shell, "--headless", "--no-first-run", "--disable-background-networking",
                "--disable-extensions", "--user-data-dir=" + profile, url]
    return [shutil.which("firefox") or "firefox", "--headless", "--no-remote",
            "--profile", profile, url]


def main():
    # A snap-packaged browser cannot see an arbitrary host /tmp directory.
    parent = Path.home() if sys.platform == "linux" else None
    with tempfile.TemporaryDirectory(prefix="panel-", dir=parent) as profile, \
            HTTPServer(("127.0.0.1", 0), Fixture) as server:
        server.route = "/" + secrets.token_hex(16)
        server.result = None
        server.timeout = 0.3
        url = f"http://127.0.0.1:{server.server_port}{server.route}"
        browser = subprocess.Popen(command(profile, url), stdin=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 40
            while server.result is None and time.monotonic() < deadline and browser.poll() is None:
                server.handle_request()
            if server.result != dict.fromkeys(CHECKS, True):
                raise RuntimeError(f"panel assertions failed: {server.result}, exit={browser.poll()}")
            print(sys.platform, server.result)
        finally:
            if browser.poll() is None:
                browser.terminate()
                try:
                    browser.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    browser.kill()
                    browser.wait()
            if sys.platform == 'win32':
                time.sleep(1)  # Allow child processes to release the temporary profile.


if __name__ == "__main__":
    main()
