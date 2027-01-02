"""Regression checks for scripts/cargo_test.py. Run with python scripts/test_scratch.py."""

import os
from pathlib import Path
import sys
import tempfile
import unittest

from unittest.mock import patch

from cargo_test import main, run_tests
import test_windows_native_workers as workers


class NativeWorkerTests(unittest.TestCase):
    def test_low_caller_stops_before_cargo(self):
        with patch.dict("os.environ", {"SystemRoot": "Windows"}), patch(
            "test_windows_native_workers.subprocess.check_output",
            return_value=b'"label","type","S-1-16-4096",""',
        ), self.assertRaisesRegex(SystemExit, "Medium"):
            workers.host_target()

    def test_missing_ignored_test_cannot_give_a_false_pass(self):
        listing = "\n".join(f"{case}: test" for case in workers.CASES[:-1])
        with patch("test_windows_native_workers.subprocess.check_output", return_value=listing), \
                self.assertRaisesRegex(SystemExit, "Missing ignored"):
            workers.run(Path("debug/deps/app.exe"))

    def test_real_worker_failures_propagate(self):
        listing = "\n".join(f"{case}: test" for case in workers.CASES)
        app = Path("debug/deps/app.exe")
        with patch("test_windows_native_workers.subprocess.check_output", return_value=listing), \
                patch("test_windows_native_workers.run_tests", return_value=101) as run:
            self.assertEqual(workers.run(app), 101)
            run.assert_called_once_with(
                [str(app), "--ignored", "--exact", *workers.CASES, "--test-threads=1"],
                parent=app.parent.parent,
            )


class ScratchTests(unittest.TestCase):
    def test_graphics_loader_policy_is_local_to_linux_test_children(self):
        key = "VK_LOADER_DISABLE_DYNAMIC_LIBRARY_UNLOADING"
        for platform, initial, expected in (
            ("linux", None, "1"),
            ("linux", "1", "1"),
            ("darwin", None, None),
            ("win32", "0", "0"),
        ):
            with self.subTest(platform=platform, initial=initial), patch.dict(os.environ):
                if initial is None:
                    os.environ.pop(key, None)
                else:
                    os.environ[key] = initial
                with patch("cargo_test.sys.platform", platform), patch("cargo_test.subprocess.run") as run:
                    run.return_value.returncode = 0
                    self.assertEqual(main(["--workspace"]), 0)
                    self.assertEqual(run.call_args.kwargs["env"].get(key), expected)
                self.assertEqual(os.environ.get(key), initial)

    def test_conflicting_linux_loader_policy_stops_before_running_tests(self):
        key = "VK_LOADER_DISABLE_DYNAMIC_LIBRARY_UNLOADING"
        with patch.dict(os.environ, {key: "0"}), patch("cargo_test.sys.platform", "linux"):
            with patch("cargo_test.subprocess.run") as run, patch("cargo_test.sys.stderr") as error:
                self.assertEqual(main([]), 2)
                run.assert_not_called()
                self.assertIn(key, str(error.write.call_args_list))
                self.assertEqual(os.environ[key], "0")

    def test_cargo_receives_the_complete_invocation(self):
        args = ["-p", "mondrian-app", "--all-targets", "-j1", "--", "--test-threads=1"]
        with patch("cargo_test.subprocess.run") as run:
            run.return_value.returncode = 13
            self.assertEqual(main(args), 13)
            self.assertEqual(run.call_count, 1)
            self.assertEqual(run.call_args.args[0], ["cargo", "test", *args])

    def test_owns_exactly_one_tree_even_on_failure(self):
        with tempfile.TemporaryDirectory() as parent:
            sentinel = Path(parent, "mdt-existing")
            sentinel.write_bytes(b"unrelated")
            for code in (0, 7):
                with self.subTest(code=code):
                    status = run_tests([sys.executable, "-c", """
import os, pathlib, sys, tempfile
root = pathlib.Path(tempfile.gettempdir())
assert root.parent.resolve() == pathlib.Path(sys.argv[1]).resolve()
assert all(pathlib.Path(os.environ[key]).resolve() == root.resolve()
           for key in ("TMPDIR", "TMP", "TEMP"))
(root / "runtime").mkdir()
(root / "runtime" / "project.mdp").write_bytes(b"fixture")
sys.exit(int(sys.argv[2]))
""", parent, str(code)], parent=parent)
                    self.assertEqual(status, code)
                    self.assertEqual(list(Path(parent).iterdir()), [sentinel])
                    self.assertEqual(sentinel.read_bytes(), b"unrelated")


if __name__ == "__main__":
    unittest.main()
