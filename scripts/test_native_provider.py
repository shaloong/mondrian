#!/usr/bin/env python3
"""Run the signed native-provider CLI contract with actual OS fixtures."""
import argparse
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--test-binary", required=True, type=Path)
    parser.add_argument("--compiler")
    args = parser.parse_args()
    test = args.test_binary.resolve(strict=True)
    windows = sys.platform == "win32"
    compiler = shutil.which(args.compiler or ("cl.exe" if windows else "cc"))
    if not compiler:
        parser.error("native compiler unavailable")
    source = Path(__file__).resolve().parents[1] / "crates/mondrian-extension-runtime/tests/native_probe.c"

    with tempfile.TemporaryDirectory(prefix="mondrian-native-probe-") as folder, socket.socket() as listener:
        root = Path(folder).resolve()
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        secret = root / "private.txt"
        secret.write_bytes(b"native isolation fixture")
        literal = ("L" if windows else "") + json.dumps(str(secret))
        (root / "native_probe_config.h").write_text(
            f"#define PROBE_SECRET {literal}\n#define PROBE_PORT {listener.getsockname()[1]}\n",
            encoding="utf-8",
        )
        env = dict(os.environ, MONDRIAN_NATIVE_TEST_SENTINEL="private fixture")
        for mode, variable in enumerate((
            "MONDRIAN_NATIVE_PROBE", "MONDRIAN_NATIVE_BAD_GREETING", "MONDRIAN_NATIVE_STALLED",
        )):
            output = root / (f"probe-{mode}.exe" if windows else f"probe-{mode}")
            if windows:
                compile_args = [
                    compiler, "/nologo", "/O2", "/MT", "/DUNICODE", "/D_UNICODE",
                    f"/DPROBE_MODE={mode}", f"/I{root}", str(source), f"/Fe:{output}",
                    "Ws2_32.lib", "Advapi32.lib", "/link", "/SUBSYSTEM:WINDOWS",
                ]
            else:
                compile_args = [
                    compiler, "-O2", f"-DPROBE_MODE={mode}", "-I", str(root),
                    str(source), "-o", str(output),
                ]
            subprocess.run(compile_args, cwd=root, check=True, timeout=90)
            env[variable] = str(output)
        subprocess.run([
            str(test), "--ignored", "--exact",
            "signed_native_provider_uses_confined_startup_and_retires_bad_or_stalled_workers",
            "--test-threads=1", "--nocapture",
        ], env=env, check=True, timeout=180)
        listener.setblocking(False)
        try:
            connection, _ = listener.accept()
        except BlockingIOError:
            pass
        else:
            connection.close()
            raise RuntimeError("native provider connected to host loopback")


if __name__ == "__main__":
    main()
