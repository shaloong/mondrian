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


def compile_clang(source, output, batch):
    """Build a freestanding guest. Every undefined import is a link error."""
    sdk = Path(__file__).resolve().parent
    cpp = source.suffix == ".cpp"
    language = ["-x", "c++", "-std=c++17", "-fno-exceptions", "-fno-rtti"] if cpp else [
        "-x", "c", "-std=c11"]
    # Allow Clang frontends without a Wasm backend to pass LLVM bitcode
    # to a compatible wasm-ld. Keep direct codegen for other toolchains.
    lto = os.environ.get("MONDRIAN_WASM_LTO", "0")
    if lto not in ("0", "1"):
        raise ValueError("MONDRIAN_WASM_LTO must be 0 or 1")
    # Some toolchains invoke a version-suffixed linker even when wasm-ld
    # is on PATH. Keep the executable name (lld may dispatch by argv[0]).
    linker = os.environ.get("MONDRIAN_WASM_LD")
    exports = ["buffer_v1", "timed_buffer_v1", "propose_v1"] if batch else ["transform"]
    subprocess.run([
        os.environ.get("MONDRIAN_CLANG", "clang"), "--target=wasm32-unknown-unknown",
        *([f"-fuse-ld={Path(linker).absolute()}"] if linker else []),
        *(["-flto"] if lto == "1" else []),
        *language, "-O2", "-ffreestanding", "-nostdlib", "-ffp-contract=off",
        "-Wl,--no-entry,--strip-all,--export-memory,-z,stack-size=16384",
        "-Wl,--initial-memory=65536,--max-memory=65536",
        *[f"-Wl,--export={name}" for name in exports],
        *(["-DMD_BATCH_V1"] if batch else []),
        "-I", str(sdk), "-include", str(source), str(sdk / "adapter.c"), "-o", str(output),
    ], check=True)
    return output.read_bytes()


def compile_transform(source, output, batch):
    if source.suffix != ".rs":
        return compile_clang(source, output, batch)
    adapter = Path(__file__).with_name("batch.rs" if batch else "transform.rs").resolve()
    subprocess.run([
        "rustc", "--edition=2021", "--crate-type=cdylib", "--target=wasm32v1-none",
        # Full timed batches need inlining of the checked fixed-width copies.
        # Optimizing only for size exhausts the interpreter's fuel budget.
        "-C", "opt-level=2" if batch else "opt-level=z", "-C", "panic=abort", "-C", "strip=symbols",
        "-C", "link-arg=-zstack-size=16384", "-C", "link-arg=--initial-memory=65536",
        "-C", "link-arg=--max-memory=65536", str(adapter), "-o", str(output),
    ], env=dict(os.environ, MONDRIAN_TRANSFORM_SOURCE=str(source)), check=True)
    return output.read_bytes()


def build(editor, template, output):
    editor = editor.resolve(strict=True)
    template = template.resolve(strict=True)
    package = json.loads(template.read_text(encoding="utf-8"), object_pairs_hook=unique_object)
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
                    if not source.is_relative_to(template.parent) or source.suffix not in {".rs", ".c", ".cpp"}:
                        raise ValueError("expected Rust, C or C++ source under the template directory")
                    key = (source, batch)
                    if key not in modules:
                        modules[key] = compile_transform(source, work / f"{len(modules)}.wasm", batch)
                    wasm["module"] = list(modules[key])
                if not isinstance(wasm.get("module"), list):
                    raise ValueError("wasm.module must be a byte array")

        # The editor checks both package semantics and each distinct guest
        # interface in its own worker, using the exact bytes published below.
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
