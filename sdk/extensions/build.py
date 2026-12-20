"""Build a trusted authoring template into a local Mondrian API 1 package."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate JSON key in extension template")
    return obj


def compile_transform(source, output, batch):
    adapter = Path(__file__).with_name("batch.rs" if batch else "transform.rs").resolve()
    subprocess.run([
        "rustc", "--edition=2021", "--crate-type=cdylib", "--target=wasm32v1-none",
        # Size-only inlining at z makes the batch adapter exhaust its fuel
        # at full capacity. Optimize its fixed-width row copies as well.
        "-C", "opt-level=s" if batch else "opt-level=z", "-C", "panic=abort", "-C", "strip=symbols",
        "-C", "link-arg=-zstack-size=16384", "-C", "link-arg=--initial-memory=65536",
        "-C", "link-arg=--max-memory=65536", str(adapter), "-o", str(output),
    ], env=dict(os.environ, MONDRIAN_TRANSFORM_SOURCE=str(source)), check=True)
    return output.read_bytes()


def build(editor, template, output):
    editor = editor.resolve(strict=True)
    template = template.resolve(strict=True)
    package = json.loads(template.read_text(encoding="utf-8"), object_pairs_hook=unique_object)
    worker = editor.with_name("mondrian-extension-worker" + (".exe" if os.name == "nt" else ""))
    with tempfile.TemporaryDirectory(dir=output.parent) as directory:
        work = Path(directory)
        modules = {}
        for command in package.get("commands", []):
            for step in command["steps"]:
                if not isinstance(step, dict) or "wasm" not in step:
                    continue
                wasm = step["wasm"]
                abi = wasm.get("abi", "scalar")
                batch = isinstance(abi, dict) and set(abi) == {"batch_v1"}
                if not batch and abi != "scalar":
                    raise ValueError("unknown Wasm ABI")
                if "source" in wasm:
                    if "module" in wasm:
                        raise ValueError("specify one of wasm.source and wasm.module")
                    source = (template.parent / wasm.pop("source")).resolve(strict=True)
                    if not source.is_relative_to(template.parent) or source.suffix != ".rs":
                        raise ValueError("expected Rust source under the template directory")
                    key = (source, batch)
                    if key not in modules:
                        modules[key] = compile_transform(source, work / f"{len(modules)}.wasm", batch)
                    wasm["module"] = list(modules[key])
                # The shipped interpreter owns validation. No start function or
                # transform invocation is needed to verify the scalar ABI.
                if not isinstance(wasm.get("module"), list):
                    raise ValueError("wasm.module must be a byte array")
                check = "--check-batch-v1" if batch else "--check-module"
                subprocess.run([worker, check], input=bytes(wasm["module"]),
                               env={}, timeout=5, check=True)

        candidate = work / "package.json"
        candidate.write_bytes(json.dumps(package, ensure_ascii=False, allow_nan=False,
                                        separators=(",", ":")).encode("utf-8"))
        report = subprocess.run([editor, "--extension", "check", candidate],
                                stdout=subprocess.PIPE, check=True, timeout=30)
        # Publish the exact checked file, never replace an existing destination.
        os.link(candidate, output)
        return report.stdout


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("template", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--editor", type=Path, required=True)
    args = parser.parse_args()
    try:
        sys.stdout.buffer.write(build(args.editor, args.template, args.output))
    except (OSError, ValueError, TypeError, KeyError, AttributeError, subprocess.SubprocessError) as exc:
        sys.exit(f"Extension build failed: {exc}")


if __name__ == "__main__":
    main()
