"""Exercise the published package builder against an actual editor and worker."""

import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest


@unittest.skipUnless(os.environ.get("MONDRIAN_EDITOR"), "set MONDRIAN_EDITOR to a built editor")
class PackageBuild(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.input = self.root / "source" / "template.json"
        self.input.parent.mkdir()
        (self.root / "outside.rs").write_text("pub fn transform(_: u32, v: f32) -> f32 {v}", encoding="utf-8")
        self.output = self.root / "new package.json"
        self.editor = Path(os.environ["MONDRIAN_EDITOR"]).resolve(strict=True)
        self.environment = dict(os.environ, APPDATA=str(self.root))
        sample = Path(__file__).resolve().parents[2] / "docs/extensions/examples/wasm-scale.json"
        self.package = json.loads(sample.read_text(encoding="utf-8"))

    def build(self, success):
        result = subprocess.run(
            [sys.executable, "-B", Path(__file__).with_name("build.py"),
             self.input, self.output, "--editor", self.editor],
            capture_output=True, timeout=45, env=self.environment,
        )
        self.assertEqual(result.returncode == 0, success, result.stderr)
        self.assertFalse((self.root / "mondrian/workbench-extensions.json").exists())
        if not success:
            self.assertFalse(result.stdout)
        return result.stdout

    def test_checked_package_and_no_overwrite(self):
        self.input.write_text(json.dumps(self.package), encoding="utf-8")
        self.assertEqual(json.loads(self.build(True))["id"], self.package["id"])
        self.assertEqual(json.loads(self.output.read_text(encoding="utf-8")), self.package)
        self.output.write_bytes(b"existing")
        self.build(False)
        self.assertEqual(self.output.read_bytes(), b"existing")

    def test_rust_source_can_be_installed_without_the_source_tree(self):
        module = self.package["commands"][0]["steps"][0]["wasm"]
        del module["module"]
        module["source"] = "scale.rs"
        rust = self.input.with_name("scale.rs")
        rust.write_text("pub fn transform(_: u32, v: f32) -> f32 {v * 0.5}", encoding="utf-8")
        self.input.write_text(json.dumps(self.package), encoding="utf-8")
        self.build(True)
        rust.unlink()
        packaged = json.loads(self.output.read_text(encoding="utf-8"))
        wasm = packaged["commands"][0]["steps"][0]["wasm"]
        self.assertNotIn("source", wasm)
        self.assertTrue(bytes(wasm["module"]).startswith(b"\0asm"))
        subprocess.run([self.editor, "--extension", "install", self.output,
                        "--allow-selection", "--allow-edit", "--allow-compute"],
                       check=True, capture_output=True, env=self.environment, timeout=15)

    def test_reject_before_publishing(self):
        self.input.write_text('{"api": 1, "api": 2}', encoding="utf-8")
        self.build(False)
        self.assertFalse(self.output.exists())
        step = self.package["commands"][0]["steps"][0]
        valid = step["wasm"]["module"]
        for invalid in (
            {"fields": ["scale"], "module": list(b"\0asm\x01\0\0\0")},
            {"fields": ["scale"], "source": "../outside.rs"},
            {"fields": ["scale"], "module": valid, "source": "guest.rs"},
            {"fields": ["unknown"], "module": valid},
            {"fields": ["scale"], "module": valid, "abi": {"batch_v1": {"reads": ["scale"]}}},
        ):
            step["wasm"] = invalid
            self.input.write_text(json.dumps(self.package), encoding="utf-8")
            self.build(False)
            self.assertFalse(self.output.exists())


    def test_batch_distinct_fields_and_maximum_rows(self):
        step = self.package["commands"][0]["steps"][0]
        step["wasm"] = {"fields": ["opacity"], "source": "batch.rs",
                        "abi": {"batch_v1": {"reads": ["scale"]}}}
        self.input.with_name("batch.rs").write_text(
            "use super::Clip; pub fn propose(input: &[Clip], out: &mut [Clip]) {"
            "for (row, source) in out.iter_mut().zip(input.iter().rev()) {"
            "row.opacity = Some(source.scale.unwrap()[0]); }}", encoding="utf-8")
        self.input.write_text(json.dumps(self.package), encoding="utf-8")
        self.build(True)
        package = json.loads(self.output.read_text(encoding="utf-8"))
        module = bytes(package["commands"][0]["steps"][0]["wasm"]["module"])
        rows = 32
        scales = [(i + 1) / rows for i in range(rows)]
        header = b"MXW4" + bytes([1, rows, 2, 16])
        values = b"".join(struct.pack("<8f", 0, 0, scale, 1, 0, 0, 0, 0) for scale in scales)
        worker = self.editor.with_name("mondrian-extension-worker" + self.editor.suffix)
        result = subprocess.run([worker], input=header + values + module, capture_output=True,
                                timeout=10, check=True, env=self.environment)
        expected = b"".join(struct.pack("<8f", 0, 0, 0, 0, 0, 0, 0, scale)
                            for scale in reversed(scales))
        self.assertEqual(result.stdout, b"MXW4" + expected)


    def test_exact_times_are_read_only_and_fit_a_full_batch(self):
        example = Path(__file__).resolve().parents[2] / "docs/extensions/examples/rust-earliest"
        self.package = json.loads((example / "template.json").read_text(encoding="utf-8"))
        wasm = self.package["commands"][0]["steps"][0]["wasm"]
        self.input.with_name(wasm["source"]).write_bytes((example / wasm["source"]).read_bytes())
        abi = wasm["abi"]["batch_v1"]
        for wrong in (
            {"input": "metadata"},
            {"fields": ["duration"]},
            {"abi": {"batch_v1": {"reads": ["duration", "duration"]}}},
        ):
            self.package["commands"][0]["steps"][0]["wasm"] = dict(wasm, **wrong)
            self.input.write_text(json.dumps(self.package), encoding="utf-8")
            self.build(False)
            self.assertFalse(self.output.exists())
        self.package["commands"][0]["steps"][0]["wasm"] = wasm
        abi["reads"] += ["timeline_end", "duration"]
        self.input.write_text(json.dumps(self.package), encoding="utf-8")
        self.build(True)
        package = json.loads(self.output.read_text(encoding="utf-8"))
        code = bytes(package["commands"][0]["steps"][0]["wasm"]["module"])
        worker = self.editor.with_name("mondrian-extension-worker" + self.editor.suffix)
        rows = 32
        scales = [(i + 1) / rows for i in range(rows)]
        visual = b"".join(struct.pack("<8f", 0, 0, n, 1, 0, 0, 0, 0) for n in scales)
        # These adjacent instants round to the same f64. Neither selection
        # order nor a floating-point comparison can find the correct reference.
        base = 1 << 53
        ref = rows // 2
        for mask in (32, 224):
            times = bytearray()
            for i in range(rows):
                start = base if i == ref else base + 1
                rest = (start + 1, 1, 1, 1) if mask == 224 else (0, 0, 0, 0)
                times.extend(struct.pack("<6q", start, 1, *rest))
            frame = b"MXW4" + bytes([1, rows, mask | 2, 2]) + visual
            reply = subprocess.run([worker], input=frame + times + code, capture_output=True,
                                   timeout=10, check=True, env=self.environment)
            expected = struct.pack("<8f", 0, 0, scales[ref], 1, 0, 0, 0, 0)
            self.assertEqual(reply.stdout, b"MXW4" + expected * rows)
            # No zero denominator on a declared time, no hidden fields.
            for offset in ([8, 16] if mask == 32 else [8]):
                broken = times.copy()
                struct.pack_into("<q", broken, offset, 0 if offset == 8 else 1)
                rejected = subprocess.run([worker], input=frame + broken + code, capture_output=True,
                                          timeout=10, env=self.environment)
                self.assertEqual((rejected.returncode, rejected.stdout), (65, b"MXW4"))


if __name__ == "__main__":
    unittest.main()
