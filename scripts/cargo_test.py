"""Run Cargo tests in an isolated scratch tree shared by the test children."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile


def run_tests(command, *, parent=None):
    # Don't mutate the caller's environment or search for stale names. A fixture
    # may outlive the Rust test that created it, e.g. while a worker shuts down.
    with tempfile.TemporaryDirectory(prefix="mdt-", dir=parent) as directory:
        root = str(Path(directory).absolute())
        env = dict(os.environ, TMPDIR=root, TMP=root, TEMP=root)
        result = subprocess.run(command, env=env, check=False)
        return result.returncode if result.returncode >= 0 else 128 - result.returncode


def main(args):
    return run_tests(["cargo", "test", *args])


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
