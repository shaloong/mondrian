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
        header = b"MXW5" + bytes([1, rows, 2, 16])
        values = b"".join(struct.pack("<8f", 0, 0, scale, 1, 0, 0, 0, 0) for scale in scales)
        worker = self.editor.with_name("mondrian-extension-worker" + self.editor.suffix)
        result = subprocess.run([worker], input=header + values + module, capture_output=True,
                                timeout=10, check=True, env=self.environment)
        expected = b"".join(struct.pack("<8f", 0, 0, 0, 0, 0, 0, 0, scale)
                            for scale in reversed(scales))
        self.assertEqual(result.stdout, b"MXW5" + expected)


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
            frame = b"MXW5" + bytes([1, rows, mask | 2, 2]) + visual
            reply = subprocess.run([worker], input=frame + times + code, capture_output=True,
                                   timeout=10, check=True, env=self.environment)
            expected = struct.pack("<8f", 0, 0, scales[ref], 1, 0, 0, 0, 0)
            self.assertEqual(reply.stdout, b"MXW5" + expected * rows)
            # No zero denominator on a declared time, no hidden fields.
            for offset in ([8, 16] if mask == 32 else [8]):
                broken = times.copy()
                struct.pack_into("<q", broken, offset, 0 if offset == 8 else 1)
                rejected = subprocess.run([worker], input=frame + broken + code, capture_output=True,
                                          timeout=10, env=self.environment)
                self.assertEqual((rejected.returncode, rejected.stdout), (65, b"MXW5"))


    @unittest.skipUnless(os.environ.get("MONDRIAN_CLANG"), "set MONDRIAN_CLANG for C/C++ SDK tests")
    def test_guest_languages_share_the_worker_contract(self):
        worker = self.editor.with_name("mondrian-extension-worker" + self.editor.suffix)
        step = self.package["commands"][0]["steps"][0]

        def compile_guest(suffix, source, reads=None, accepted=True):
            file = self.input.with_name("guest." + suffix)
            file.write_text(source, encoding="utf-8")
            step["wasm"] = {"source": file.name, "fields": ["scale"]}
            if reads:
                step["wasm"]["abi"] = {"batch_v1": {"reads": reads}}
            self.input.write_text(json.dumps(self.package), encoding="utf-8")
            self.build(accepted)
            if not accepted:
                self.assertFalse(self.output.exists())
                return
            package = json.loads(self.output.read_bytes())
            self.output.unlink()
            return bytes(package["commands"][0]["steps"][0]["wasm"]["module"])

        def execute(module, shape, data, expected):
            result = subprocess.run([worker], input=b"MXW5" + bytes(shape) + data + module,
                                    capture_output=True, timeout=10, env=self.environment)
            self.assertEqual(result.returncode, 65 if expected is None else 0)
            self.assertEqual(result.stdout, b"MXW5" + (expected or b""))

        rust = "pub fn transform(i:u32,v:f32)->f32 { if i==0 { v*0.5 } else { v } }"
        native = """#include "mondrian.h"
float md_transform(uint32_t i, float v) { return i == 0 ? v * 0.5f : v; }
"""
        batch_rust = """use super::Clip;
pub fn propose(input: &[Clip], output: &mut [Clip]) {
    for (i, row) in input.iter().enumerate() {
        let n = row.timing.timeline_start.map_or(i as i64, |t| t.numerator());
        if n < 0 { return; }
        output[i].scale = input[(n & 1) as usize].scale;
    }
}"""
        batch_native = """#include "mondrian.h"
int md_propose(const MdBatch *b, MdProposal *out) {
    if (b->count < 2 || b->reads != (b->timing ? MD_START | MD_SCALE : MD_SCALE) || b->writes != MD_SCALE)
        return 1;
    for (uint32_t i = 0; i < b->count; ++i) {
        const int64_t n = b->timing ? b->timing[i].timeline_start.numerator : i;
        if (n < 0) return 1;
        const MdTransform *row = b->input + (n & 1);
        out[i].values.scale[0] = row->scale[0];
        out[i].values.scale[1] = row->scale[1];
        out[i].fields = MD_SCALE;
    }
    return 0;
}"""
        rows = 32
        visual = [struct.pack("<8f", 0, 0, i+1, i+2, 0, 0, 0, 0) for i in range(rows)]
        times = [struct.pack("<6q", (1 << 53) + i, 1, 0, 0, 0, 0) for i in range(rows)]
        for language in ("rs", "c", "cpp"):
            with self.subTest(language=language):
                scalar = compile_guest(language, rust if language == "rs" else native)
                execute(scalar, [0, 2, 2, 0], struct.pack("<4f", 2, 3, 4, 5),
                        struct.pack("<4f", 1, 3, 2, 5))
                source = batch_rust if language == "rs" else batch_native
                plain = compile_guest(language, source, ["scale"])
                execute(plain, [1, 3, 2, 2], b"".join(visual[:3]), visual[0] + visual[1] + visual[0])
                batch = compile_guest(language, source, ["scale", "timeline_start"])
                execute(batch, [1, rows, 34, 2], b"".join(visual + times),
                        b"".join(visual[i % 2] for i in range(rows)))
                # Reject the final row. No prefix of an earlier proposal may escape.
                negative = struct.pack("<6q", -1, 1, 0, 0, 0, 0)
                execute(batch, [1, rows, 34, 2], b"".join(visual + times[:-1] + [negative]), None)
                # Same interpreter fuel budget for every authoring language.
                spin = ("pub fn transform(_:u32,_:f32)->f32 { loop {} }" if language == "rs"
                        else "volatile unsigned busy = 1;\n" +
                        native.replace("return i == 0", "while (busy) {} return i == 0"))
                execute(compile_guest(language, spin), [0, 1, 2, 0], struct.pack("<2f", 1, 1), None)
                if language != "rs":
                    compile_guest(language, native.replace("v * 0.5f", "ambient()")
                                  .replace("float md_transform", "float ambient(void); float md_transform"),
                                  accepted=False)
                    compile_guest(language, "volatile char big[65536];\n" +
                                  native.replace("v * 0.5f", "big[i]"), accepted=False)


if __name__ == "__main__":
    unittest.main()
