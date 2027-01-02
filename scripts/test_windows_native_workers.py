"""Build the AppContainer host and its sibling Worker in one Windows Cargo tree."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys

from cargo_test import run_tests


CASES = (
    "app_ui::extensions::tests::authoring::javascript_matches_earliest_shot_through_workbench_and_undo",
    "app_ui::extensions::tests::authoring::javascript_error_retires_private_instance_without_editing_or_suspending_package",
    "app_ui::extensions::tests::authoring::script_editor_runs_temporary_source_previews_and_undoes_without_installing",
)


def host_target():
    # The numeric mandatory label SID is independent of the Windows UI language.
    whoami = Path(os.environ["SystemRoot"]) / "System32" / "whoami.exe"
    groups = subprocess.check_output([whoami, "/groups", "/fo", "csv", "/nh"])
    level = re.search(rb'"S-1-16-(\d+)"', groups)
    if not level or int(level[1]) < 8192:
        raise SystemExit("Run from an ordinary Windows developer shell with a Medium integrity token.")
    return Path(os.environ["LOCALAPPDATA"]) / "Mondrian" / "target-windows"


def build(target):
    # Use Cargo's artifact paths, never a possibly stale glob in debug/deps.
    common = ["--locked", "--target-dir", str(target), "--message-format=json-render-diagnostics"]

    def executable(command, name):
        result = subprocess.run(
            ["cargo", *command, *common], stdout=subprocess.PIPE, check=True
        )
        matches = {
            Path(event["executable"])
            for line in result.stdout.splitlines()
            if (event := json.loads(line))["reason"] == "compiler-artifact"
            and event["target"]["name"] == name
            and event.get("executable")
        }
        if len(matches) != 1:
            raise SystemExit(f"Expected one Cargo executable for {name}, got {matches}")
        return matches.pop()

    worker = executable(
        ["build", "--profile", "test", "-p", "mondrian-extension-runtime",
         "--bin", "mondrian-extension-worker"],
        "mondrian-extension-worker",
    )
    app = executable(["test", "--no-run", "-p", "mondrian-app", "--lib"], "mondrian_app")
    if app.parent.name != "deps" or worker.parent != app.parent.parent:
        raise SystemExit(f"App and Worker are not siblings in the same profile: {app}, {worker}")
    return app


def run(app):
    command = [str(app), "--ignored", "--exact", *CASES, "--test-threads=1"]
    # libtest exits successfully even if a renamed filter selects zero tests.
    listing = subprocess.check_output([*command, "--list"], encoding="utf-8")
    found = {line.removesuffix(": test") for line in listing.splitlines() if line.endswith(": test")}
    if found != set(CASES):
        raise SystemExit(f"Missing ignored native Worker tests: {sorted(set(CASES) - found)}")
    return run_tests(command, parent=app.parent.parent)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, help="Trusted local Windows build directory")
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("this qualification requires Windows")
    default = host_target()
    target = (args.target_dir or Path(os.environ.get("CARGO_TARGET_DIR") or default)).resolve()
    print(f"Native Worker host target: {target}", flush=True)
    app = build(target)
    print(f"Running native Worker tests from {app}", flush=True)
    return run(app)


if __name__ == "__main__":
    sys.exit(main())
