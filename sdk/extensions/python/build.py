#!/usr/bin/env python3
"""Build a local, relocatable CPython batch-transform provider artifact.

The selected development interpreter must be trusted and contain its native
embedding library/headers. Optional dependencies are explicit verified wheels,
installed offline into this artifact only. No code is installed into Mondrian.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import zipfile


INFO = """import json,sys,sysconfig
print(json.dumps(dict(version=list(sys.version_info[:3]),base=sys.base_prefix,
stdlib=sysconfig.get_path('stdlib'),include=sysconfig.get_path('include'),
libdir=sysconfig.get_config_var('LIBDIR'),library=sysconfig.get_config_var('LDLIBRARY'),
soname=sysconfig.get_config_var('INSTSONAME'))))"""


def interpreter(python):
    info = json.loads(subprocess.check_output([str(python), "-I", "-c", INFO]))
    if info["version"][:2] < [3, 12]:
        raise ValueError("CPython 3.12 or later is required")
    base = Path(info["base"]).resolve(strict=True)
    version = ".".join(map(str, info["version"][:2]))
    include = Path(info["include"])
    if not (include / "Python.h").is_file():
        include = base / "include" / ("python" + version)
    if not (include / "Python.h").is_file():
        raise ValueError("selected Python distribution has no embedding headers")
    return info, base, version, include


def within(path, root):
    real = path.resolve(strict=True)
    if not real.is_relative_to(root):
        raise ValueError(f"external file in Python distribution: {path.name}")
    return real


def copy_file(source, target, base):
    actual = within(source, base)
    if not actual.is_file():
        raise ValueError(f"expected a regular file: {source.name}")
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(actual, target)


def stdlib_zip(stdlib, target, base):
    with zipfile.ZipFile(target, "w", compression=zipfile.ZIP_STORED, allowZip64=False) as archive:
        for parent, dirs, files in os.walk(stdlib, followlinks=False):
            dirs[:] = sorted(d for d in dirs if d not in {
                "site-packages", "lib-dynload", "__pycache__", "test", "tests",
            })
            for file in sorted(files):
                source = Path(parent) / file
                if source.suffix in {".pyc", ".pyo"}:
                    continue
                archive.write(within(source, base), source.relative_to(stdlib).as_posix())


def prepare_runtime(root, info, base, version, include, compiler, source):
    windows = sys.platform == "win32"
    worker = root / ("worker.exe" if windows else "worker")
    if windows:
        lib = base / "libs" / f"python{version.replace('.', '')}.lib"
        if not lib.is_file():
            raise ValueError("missing CPython import library")
        command = [
            compiler, "/nologo", "/O2", "/MT", "/DUNICODE", "/D_UNICODE",
            f"/I{include}", str(source), f"/Fe:{worker}", "/link",
            f"/LIBPATH:{lib.parent}", lib.name, "/SUBSYSTEM:WINDOWS",
        ]
        for native in sorted(base.glob("*.dll")):
            copy_file(native, root / native.name, base)
        for native in sorted((base / "DLLs").iterdir()):
            if native.suffix.lower() in {".pyd", ".dll"}:
                copy_file(native, root / "DLLs" / native.name, base)
    else:
        libdir = Path(info["libdir"] or base / "lib")
        lib = libdir / (info["library"] or "")
        if not lib.is_file():
            libdir = base / "lib"
            lib = libdir / (info["library"] or "")
        if not lib.is_file():
            raise ValueError("missing shared CPython library")
        relative_lib = root / "lib"
        relative_lib.mkdir()
        patterns = ("*.dylib",) if sys.platform == "darwin" else ("*.so", "*.so.*")
        for pattern in patterns:
            for native in sorted(libdir.glob(pattern)):
                # The development linker alias is not a second runtime
                # image. ELF loads the canonical SONAME from the payload.
                if (sys.platform == "linux" and native.is_symlink()
                        and native.name == info["library"]
                        and native.resolve().name == info["soname"]
                        and native.name != info["soname"]):
                    continue
                copy_file(native, relative_lib / native.name, base)
        dynload = base / "lib" / ("python" + version) / "lib-dynload"
        for native in sorted(dynload.iterdir()):
            if native.is_file() and native.suffix in {".so", ".dylib"}:
                copy_file(native, root / "lib" / ("python" + version) / "lib-dynload" / native.name, base)
        rpath = "@loader_path/lib" if sys.platform == "darwin" else "$ORIGIN/lib"
        command = [
            compiler, "-O2", "-I", str(include), str(source), str(lib),
            "-Wl,-rpath," + rpath, "-o", str(worker),
        ]
    # Keep compiler/object files outside the payload. No publisher artifact
    # is published until compilation and all dependency verification succeed.
    subprocess.run(command, cwd=root.parent, check=True)
    if sys.platform == "darwin":
        original = subprocess.check_output(["otool", "-D", str(lib)], text=True).splitlines()[1].strip()
        expected = "@rpath/" + lib.name
        if original != expected:
            subprocess.run(["install_name_tool", "-change", original, expected, str(worker)], check=True)
            subprocess.run(["codesign", "--force", "--sign", "-", str(worker)], check=True)
    stdlib_zip(Path(info["stdlib"]), root / "stdlib.zip", base)
    notices = [(label, file) for label, location in [("runtime",base),("stdlib",Path(info["stdlib"]))]
               for file in sorted(location.glob("LICENSE*")) if file.is_file()]
    if not notices:
        raise ValueError("selected CPython runtime is missing its license notices")
    for label,license_file in notices:
        copy_file(license_file, root / "licenses" / (label+"-"+license_file.name), base)
    if (base / "licenses").is_dir():
        for license_file in sorted((base / "licenses").rglob("*")):
            if license_file.is_file():
                copy_file(license_file, root / "licenses" / license_file.relative_to(base / "licenses"), base)
    shutil.copyfile(source.with_name("provider.py"), root / "provider.py")


def install_wheels(python, requirements, destination, temporary):
    if not requirements:
        return
    wheel_dir = temporary / "wheels"
    wheel_dir.mkdir()
    copies = []
    for requirement in requirements:
        expected, separator, name = requirement.partition("=")
        if not separator or len(expected) != 64 or any(c not in "0123456789abcdef" for c in expected):
            raise ValueError("--wheel expects SHA256=/absolute/path/file.whl")
        source = Path(name).resolve(strict=True)
        if source.suffix != ".whl" or not source.is_file():
            raise ValueError("dependencies must be local wheels")
        target = wheel_dir / source.name
        if target.exists():
            raise ValueError("duplicate wheel name")
        shutil.copyfile(source, target)
        with target.open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != expected:
                raise ValueError(f"wheel digest mismatch: {source.name}")
        copies.append(str(target))
    environment = {key: value for key, value in os.environ.items()
                   if not key.startswith(("PIP_", "PYTHON"))}
    subprocess.run([
        str(python), "-I", "-m", "pip", "--isolated", "--disable-pip-version-check",
        "install", "--no-index", "--no-deps", "--only-binary=:all:", "--no-compile",
        "--target", str(destination), *copies,
    ], cwd=temporary, env=environment, check=True)
    # pip's direct-url provenance embeds the developer's machine path.
    for report in destination.glob("*.dist-info/direct_url.json"):
        report.unlink()


def build(python, output, compiler, wheels):
    info, base, version, include = interpreter(python)
    source = Path(__file__).resolve().with_name("worker.c")
    if not compiler:
        compiler = shutil.which("cl.exe" if sys.platform == "win32" else "cc")
    if not compiler:
        raise ValueError("native C compiler unavailable")
    with tempfile.TemporaryDirectory(prefix="mondrian-python-build-", dir=output.parent) as work:
        temporary = Path(work)
        root = temporary / "payload"
        root.mkdir()
        prepare_runtime(root, info, base, version, include, compiler, source)
        install_wheels(python, wheels, root / "site-packages", temporary)
        headless_dlls = 0
        if sys.platform == "win32":
            from windows_payload import prepare
            headless_dlls = prepare(root)
        candidate = temporary / "provider.zip"
        cost = 0
        count = 0
        with zipfile.ZipFile(candidate, "w", compression=zipfile.ZIP_DEFLATED, allowZip64=False) as archive:
            for file in sorted(root.rglob("*")):
                if file.is_dir():
                    continue
                if file.is_symlink() or not file.is_file():
                    raise ValueError("runtime payload must contain only regular files")
                archive.write(file, file.relative_to(root).as_posix())
                count += 1
                cost += file.stat().st_size
        if not 1 <= count <= 4096 or not 1 <= cost <= 1024 ** 3 or candidate.stat().st_size > 512 * 1024 ** 2:
            raise ValueError("runtime bundle exceeds the host's signed artifact limits")
        # No implicit replacement of an existing output artifact.
        with candidate.open("rb") as source_file:
            result = output.open("xb")
            try:
                with result:
                    shutil.copyfileobj(source_file, result)
            except BaseException:
                output.unlink()
                raise
        return {"python": ".".join(map(str, info["version"])),
                "script_language": {"name": "Python", "extension": "py", "comment": "hash"},
                "bundle": {"files": count, "expanded_bytes": cost},
                "archive_bytes": output.stat().st_size, "headless_dlls": headless_dlls}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--python", type=Path, required=True)
    parser.add_argument("--compiler")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--wheel", action="append", default=[])
    args = parser.parse_args()
    python = args.python.resolve(strict=True)
    output = args.output.absolute()
    if output.exists():
        parser.error("output already exists")
    print(json.dumps(build(python, output, args.compiler, args.wheel)))


if __name__ == "__main__":
    sys.dont_write_bytecode = True
    main()
