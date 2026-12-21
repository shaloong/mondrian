#!/usr/bin/env python3
"""Qualify real, separate CPython provider environments via the workbench."""
import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workbench-test-binary",type=Path,required=True)
    parser.add_argument("--python",type=Path,required=True)
    parser.add_argument("--wheel",action="append",required=True)
    args=parser.parse_args()
    if len(args.wheel)!=2:
        parser.error("provide verified packaging and MarkupSafe wheels")
    python=args.python.resolve(strict=True)
    builder=Path(__file__).resolve().parents[1]/"sdk/extensions/python/build.py"
    test=args.workbench_test_binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="mondrian-python-provider-") as folder, socket.socket() as listener:
        root=Path(folder)
        env=dict(os.environ)
        for name,wheels in [("BASE",[]),("DEPS",args.wheel)]:
            output=root/f"{name.lower()}.zip"
            command=[str(python),"-B",str(builder),"--python",str(python),"--output",str(output)]
            for wheel in wheels:
                command.extend(["--wheel",wheel])
            built=subprocess.run(command,check=True,capture_output=True,timeout=240)
            metadata=json.loads(built.stdout.splitlines()[-1])
            print(name,metadata,flush=True)
            env[f"MONDRIAN_PYTHON_{name}"]=str(output)
            env[f"MONDRIAN_PYTHON_{name}_META"]=json.dumps(metadata)
        listener.bind(("127.0.0.1",0))
        listener.listen()
        secret=root/"outside-payload.txt"
        secret.write_bytes(b"host-only Python fixture")
        env.update(MONDRIAN_PYTHON_PRIVATE=str(secret),
                   MONDRIAN_PYTHON_PORT=str(listener.getsockname()[1]),
                   MONDRIAN_PYTHON_TEST_SENTINEL="host-only")
        run=subprocess.run([str(test),"--ignored","python_provider_to_workbench","--test-threads=1","--nocapture"],
                           env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,timeout=180)
        log=run.stdout.decode("utf-8","replace")
        print(log,end="")
        run.check_returncode()
        if "test result: ok. 1 passed;" not in log:
            raise RuntimeError("Python workbench qualification did not run")
        assert secret.read_bytes()==b"host-only Python fixture"
        listener.setblocking(False)
        try:
            connection,_=listener.accept()
        except BlockingIOError:
            pass
        else:
            connection.close()
            raise RuntimeError("Python guest connected to host loopback")

if __name__=="__main__":
    main()
