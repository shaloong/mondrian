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
        # libtest bypasses the product's prepare_graphics_process entrypoint.
        # Independent Vulkan owners can race the loader's driver unload path.
        if sys.platform == "linux":
            policy = "VK_LOADER_DISABLE_DYNAMIC_LIBRARY_UNLOADING"
            if env.setdefault(policy, "1") != "1":
                print(f"Linux graphics tests require {policy}=1. Remove the conflicting value.",
                      file=sys.stderr)
                return 2
        result = subprocess.run(command, env=env, check=False)
        return result.returncode if result.returncode >= 0 else 128 - result.returncode


def main(args):
    return run_tests(["cargo", "test", *args])


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
