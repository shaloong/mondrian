#!/usr/bin/env python3
"""Run the signed native-provider CLI contract with actual OS fixtures."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import uuid
import zipfile


@contextmanager
def private_host_registry():
    if sys.platform != "win32":
        yield None
        return
    import winreg

    path = "Software\\Mondrian.NativeProbe." + uuid.uuid4().hex
    key = winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER, path, 0, winreg.KEY_ALL_ACCESS)
    try:
        with key:
            winreg.SetValueEx(key, "Fixture", 0, winreg.REG_SZ, "native isolation fixture")
            assert winreg.QueryValueEx(key, "Fixture")[0] == "native isolation fixture"
        yield path
    finally:
        winreg.DeleteKey(winreg.HKEY_CURRENT_USER, path)


def windows_processes():
    import ctypes
    from ctypes import wintypes as w

    class Entry(ctypes.Structure):
        _fields_ = [
            ("size", w.DWORD), ("usage", w.DWORD), ("pid", w.DWORD),
            ("heap", ctypes.c_size_t), ("module", w.DWORD), ("threads", w.DWORD),
            ("parent", w.DWORD), ("priority", w.LONG), ("flags", w.DWORD),
            ("name", w.WCHAR * 260),
        ]
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateToolhelp32Snapshot.argtypes = [w.DWORD, w.DWORD]
    kernel.CreateToolhelp32Snapshot.restype = w.HANDLE
    for function in (kernel.Process32FirstW, kernel.Process32NextW):
        function.argtypes = [w.HANDLE, ctypes.POINTER(Entry)]
        function.restype = w.BOOL
    kernel.CloseHandle.argtypes = [w.HANDLE]
    handle = kernel.CreateToolhelp32Snapshot(2, 0)
    if handle == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    rows = []
    try:
        entry = Entry()
        entry.size = ctypes.sizeof(entry)
        present = kernel.Process32FirstW(handle, ctypes.byref(entry))
        while present:
            rows.append((entry.pid, entry.parent, entry.name))
            present = kernel.Process32NextW(handle, ctypes.byref(entry))
        return rows
    finally:
        kernel.CloseHandle(handle)


def processes():
    if sys.platform == "win32":
        return windows_processes()
    result = subprocess.run(["ps", "-axo", "pid=,ppid=,comm="],
                            capture_output=True, text=True, check=True, timeout=10)
    rows = []
    for line in result.stdout.splitlines():
        pid, parent, name = line.strip().split(None, 2)
        rows.append((int(pid), int(parent), Path(name).name))
    return rows


def descendants(parent):
    rows = processes()
    ids = {parent}
    while True:
        added = {pid for pid, owner, _ in rows if owner in ids}
        if added <= ids:
            break
        ids.update(added)
    return [(pid, name) for pid, _, name in rows if pid in ids and pid != parent]


@contextmanager
def exit_watch(pid):
    """Observe death of this process identity, never a recycled numeric PID."""
    if sys.platform == "win32":
        import ctypes
        from ctypes import wintypes as w
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]
        kernel.OpenProcess.restype = w.HANDLE
        kernel.WaitForSingleObject.argtypes = [w.HANDLE, w.DWORD]
        kernel.WaitForSingleObject.restype = w.DWORD
        kernel.CloseHandle.argtypes = [w.HANDLE]
        handle = kernel.OpenProcess(0x00100000, False, pid)
        if not handle:
            raise ctypes.WinError(ctypes.get_last_error())

        def wait(seconds):
            result = kernel.WaitForSingleObject(handle, int(seconds * 1000))
            if result not in (0, 258):
                raise ctypes.WinError(ctypes.get_last_error())
            return result == 0
        try:
            yield wait
        finally:
            kernel.CloseHandle(handle)
    elif sys.platform == "linux":
        import select
        fd = os.pidfd_open(pid)
        try:
            poller = select.poll()
            poller.register(fd, select.POLLIN)
            yield lambda seconds: bool(poller.poll(int(seconds * 1000)))
        finally:
            os.close(fd)
    elif sys.platform == "darwin":
        import select
        queue = select.kqueue()
        try:
            queue.control([select.kevent(
                pid, filter=select.KQ_FILTER_PROC,
                flags=select.KQ_EV_ADD | select.KQ_EV_ONESHOT,
                fflags=select.KQ_NOTE_EXIT,
            )], 0, 0)
            yield lambda seconds: bool(queue.control([], 1, seconds))
        finally:
            queue.close()
    else:
        raise RuntimeError("crash qualification unsupported")


def crash_check(args):
    editor = args.editor.resolve(strict=True)
    root = args.inventory_root.resolve(strict=True)
    env = dict(os.environ, HOME=str(root), APPDATA=str(root))
    instances = root / "mondrian/runtime-instances"
    child = subprocess.Popen([str(editor), "--extension", "verify-provider", args.provider],
                             env=env, cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        deadline = time.monotonic() + 5
        image_name = "worker.exe" if sys.platform == "win32" else "worker"
        while True:
            native = [pid for pid, name in descendants(child.pid) if name == image_name]
            if len(native) == 1:
                break
            if len(native) > 1 or child.poll() is not None or time.monotonic() >= deadline:
                raise RuntimeError(f"expected one live native descendant, observed {native}")
            time.sleep(0.025)
        with exit_watch(native[0]) as wait:
            if wait(0.10) or child.poll() is not None:
                raise RuntimeError("native fixture exited before host crash")
            if not instances.is_dir() or not any(instances.iterdir()):
                raise RuntimeError("missing live instance lease")
            child.kill()
            child.wait(timeout=10)
            if not wait(4.0):
                # The compiled failure fixture has its own finite timeout.
                # Wait for it rather than signaling a potentially reused PID.
                wait(31)
                raise RuntimeError("native child outlived the crashed editor")
        cleaned = subprocess.run(
            [str(editor), "--extension", "prune-workers"], cwd=root, env=env,
            capture_output=True, check=True, timeout=20,
        )
        report = json.loads(cleaned.stdout)
        if report["removed_instances"] < 1 or any(instances.iterdir()):
            raise RuntimeError("crashed instance resources were not recovered")
        print("editor crash: real native child exited; private image and instance recovered")
    finally:
        if child.poll() is None:
            child.kill()
            child.wait(timeout=10)
        child.stdout.close()
        child.stderr.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--test-binary", type=Path)
    parser.add_argument("--workbench-test-binary", type=Path)
    parser.add_argument("--compiler")
    parser.add_argument("--benchmark", action="store_true",
                        help="compare identical trusted native work in ordinary and confined processes")
    parser.add_argument("--resource-pressure", action="store_true",
                        help="run bounded OS resource pressure checks in addition to normal conformance")
    parser.add_argument("--crash-check", action="store_true")
    parser.add_argument("--editor", type=Path)
    parser.add_argument("--inventory-root", type=Path)
    parser.add_argument("--provider")
    args = parser.parse_args()
    if args.crash_check:
        if not (args.editor and args.inventory_root and args.provider):
            parser.error("crash check requires editor, inventory root and provider")
        crash_check(args)
        return
    if args.test_binary is None:
        parser.error("test binary required")
    test = args.test_binary.resolve(strict=True)
    if args.resource_pressure and sys.platform == "darwin":
        memory = int(subprocess.check_output(["sysctl", "-n", "hw.memsize"], text=True))
        status = subprocess.check_output(["memory_pressure", "-Q"], text=True)
        free = next(int(line.split()[-1].rstrip("%"))
                    for line in status.splitlines() if "System-wide memory free percentage" in line)
        if memory * free // 100 < 3 * 1024**3:
            raise RuntimeError("resource pressure test requires at least 3 GiB of available memory")
    windows = sys.platform == "win32"
    compiler = shutil.which(args.compiler or ("cl.exe" if windows else "cc"))
    if not compiler:
        parser.error("native compiler unavailable")
    source = Path(__file__).resolve().parents[1] / "crates/mondrian-extension-runtime/tests/native_probe.c"

    with (
        tempfile.TemporaryDirectory(prefix="mondrian-native-probe-") as folder,
        socket.socket() as listener,
        private_host_registry() as registry,
    ):
        root = Path(folder).resolve()
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        secret = root / "private.txt"
        secret.write_bytes(b"native isolation fixture")
        literal = ("L" if windows else "") + json.dumps(str(secret), ensure_ascii=False)
        header = f"#define PROBE_SECRET {literal}\n#define PROBE_PORT {listener.getsockname()[1]}\n"
        if windows:
            # Positive and negative controls for LPAC. Non-inheriting ACLs
            # are applied only inside this disposable fixture directory.
            ordinary = root / "all-app-packages.txt"
            restricted = root / "all-restricted-app-packages.txt"
            ordinary.write_bytes(b"fixture")
            restricted.write_bytes(b"fixture")
            ordinary_sid = "S-1-15-2-1"
            restricted_sid = "S-1-15-2-2"
            icacls = Path(os.environ["SystemRoot"]) / "System32/icacls.exe"
            for path, sids in (
                (root, (ordinary_sid, restricted_sid)),
                (ordinary, (ordinary_sid,)),
                (restricted, (restricted_sid,)),
            ):
                subprocess.run(
                    [str(icacls), str(path), "/grant", *[f"*{sid}:(RX)" for sid in sids]],
                    check=True, capture_output=True, timeout=15,
                )
            header += f"#define PROBE_AAP L{json.dumps(str(ordinary), ensure_ascii=False)}\n"
            header += f"#define PROBE_ARAP L{json.dumps(str(restricted), ensure_ascii=False)}\n"
            header += f"#define PROBE_REGISTRY L{json.dumps(registry)}\n"
        (root / "native_probe_config.h").write_text(header, encoding="utf-8")
        env = dict(os.environ, MONDRIAN_NATIVE_TEST_SENTINEL="private fixture",
                   MONDRIAN_NATIVE_TEST_PYTHON=sys.executable,
                   MONDRIAN_NATIVE_TEST_RUNNER=str(Path(__file__).resolve()))
        env.pop("MONDRIAN_NATIVE_BENCHMARK", None)
        if args.benchmark:
            if not args.workbench_test_binary:
                raise RuntimeError("--benchmark requires --workbench-test-binary")
            env["MONDRIAN_NATIVE_BENCHMARK"] = "1"
        env.pop("MONDRIAN_NATIVE_PRESSURE", None)
        env.pop("MONDRIAN_NATIVE_CPU_STALLED", None)
        variables = ["MONDRIAN_NATIVE_PROBE", "MONDRIAN_NATIVE_BAD_GREETING", "MONDRIAN_NATIVE_STALLED"]
        if args.resource_pressure:
            variables.extend(["MONDRIAN_NATIVE_PRESSURE", "MONDRIAN_NATIVE_CPU_STALLED"])
        for mode, variable in enumerate(variables):
            output = root / (f"probe-{mode}.exe" if windows else f"probe-{mode}")
            if windows:
                compile_args = [
                    compiler, "/nologo", "/utf-8", "/O2", "/MT", "/DUNICODE", "/D_UNICODE",
                    f"/DPROBE_MODE={mode}", f"/I{root}", str(source), f"/Fe:{output}",
                    "Ws2_32.lib", "Advapi32.lib", "/link", "/SUBSYSTEM:WINDOWS",
                ]
            else:
                compile_args = [
                    compiler, "-O2", f"-DPROBE_MODE={mode}", "-I", str(root),
                    str(source), "-o", str(output),
                ]
            subprocess.run(compile_args, cwd=root, check=True, timeout=90)
            env[variable] = str(output)
            if variable == "MONDRIAN_NATIVE_PRESSURE":
                subprocess.run([str(output), "--resource-control"], env=env, check=True, timeout=20)
        completed = subprocess.run([
            str(test), "--ignored", "--exact",
            "signed_native_provider_uses_confined_startup_and_retires_bad_or_stalled_workers",
            "--test-threads=1", "--nocapture",
        ], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=180)
        result = completed.stdout.decode("utf-8", "replace")
        print(result, end="")
        completed.check_returncode()
        if "test result: ok. 1 passed;" not in result:
            raise RuntimeError("native provider conformance test did not run")
        if args.workbench_test_binary:
            for mode in range(6):
                web_source = source.with_name("native_web_probe.c")
                output = root / (f"web-{mode}.exe" if windows else f"web-{mode}")
                if windows:
                    compile_args = [
                        compiler, "/nologo", "/utf-8", "/O2", "/MT", "/DUNICODE", "/D_UNICODE",
                        f"/DPROBE_MODE={mode}", str(web_source), f"/Fe:{output}",
                        "/link", "/SUBSYSTEM:WINDOWS",
                    ]
                else:
                    compile_args = [compiler, "-O2", f"-DPROBE_MODE={mode}", str(web_source), "-o", str(output)]
                subprocess.run(compile_args, cwd=root, check=True, timeout=90)
                env[f"MONDRIAN_NATIVE_WEB_{mode}"] = str(output)
            compute = source.with_name("native_compute_probe.c")
            output = root / ("compute.exe" if windows else "compute")
            if windows:
                compile_args = [
                    compiler, "/nologo", "/utf-8", "/O2", "/MT", "/DUNICODE", "/D_UNICODE",
                    str(compute), f"/Fe:{output}", "/link", "/SUBSYSTEM:WINDOWS",
                ]
            else:
                compile_args = [compiler, "-O2", str(compute), "-o", str(output)]
            subprocess.run(compile_args, cwd=root, check=True, timeout=90)
            env["MONDRIAN_NATIVE_COMPUTE"] = str(output)
            policy = root / ("native-guest-policy.exe" if windows else "native-guest-policy")
            if windows:
                compile_args = [
                    compiler, "/nologo", "/utf-8", "/O2", "/MT", "/DUNICODE", "/D_UNICODE",
                    "/DPROBE_MODE=0", "/DPROBE_GUEST=1", f"/I{root}", str(source), f"/Fe:{policy}",
                    "Ws2_32.lib", "Advapi32.lib", "/link", "/SUBSYSTEM:WINDOWS",
                ]
            else:
                compile_args = [compiler, "-O2", "-DPROBE_MODE=0", "-DPROBE_GUEST=1", "-I", str(root), str(source), "-o", str(policy)]
            subprocess.run(compile_args,cwd=root,check=True,timeout=90)
            env["MONDRIAN_NATIVE_GUEST_POLICY"]=str(policy)
            bundled=root/("bundle-probe.exe" if windows else "bundle-probe")
            if windows:
                compile_args=[compiler,"/nologo","/utf-8","/O2","/MT","/DUNICODE","/D_UNICODE","/DBUNDLE_PROBE",
                    str(compute),f"/Fe:{bundled}","/link","/SUBSYSTEM:WINDOWS"]
            else:
                compile_args=[compiler,"-O2","-DBUNDLE_PROBE",str(compute),"-o",str(bundled)]
            subprocess.run(compile_args,cwd=root,check=True,timeout=90)
            archive=root/"bundle.zip"
            with zipfile.ZipFile(archive,"w",compression=zipfile.ZIP_DEFLATED,allowZip64=False) as bundle:
                bundle.write(bundled,"worker.exe" if windows else "worker")
                bundle.writestr("data.txt",b"verified payload")
            env["MONDRIAN_NATIVE_BUNDLE"]=str(archive)
            env["MONDRIAN_NATIVE_BUNDLE_BYTES"]=str(bundled.stat().st_size+16)
            sdk = source.parents[3] / "sdk/extensions"
            examples = source.parents[3] / "docs/extensions/examples/native-match"
            for language, filename in [("C", "match.c"), ("CPP", "match.cpp"), ("RUST", "match.rs")]:
                output = root / (f"guest-{language}.exe" if windows else f"guest-{language}")
                if language == "RUST":
                    compile_args = [
                        os.environ.get("RUSTC", "rustc"), "--edition=2024", "-C", "opt-level=2", "-D", "warnings",
                        "-C", "panic=abort",
                        *(["-C", "target-feature=+crt-static"] if windows else []),
                        str(sdk / "native.rs"), "-o", str(output),
                    ]
                    build_env = dict(env, MONDRIAN_NATIVE_SOURCE=str(examples / filename))
                elif windows:
                    compile_args = [
                        compiler, "/nologo", "/utf-8", "/O2", "/MT", "/DUNICODE", "/D_UNICODE",
                        *(["/TP", "/std:c++17", "/EHsc"] if language == "CPP" else ["/TC", "/std:c11"]),
                        f"/I{sdk}", str(sdk / "native.c"), str(examples / filename),
                        f"/Fe:{output}", "/link", "/SUBSYSTEM:WINDOWS",
                    ]
                    build_env = env
                else:
                    command = shutil.which("c++") if language == "CPP" else compiler
                    if not command:
                        raise RuntimeError("C++ compiler unavailable")
                    compile_args = [
                        command, "-O2", *(["-x", "c++", "-std=c++17"] if language == "CPP" else ["-std=c11"]),
                        "-I", str(sdk), str(sdk / "native.c"), str(examples / filename), "-o", str(output),
                    ]
                    build_env = env
                # rustup's repository-pinned toolchain is resolved relative to
                # its working directory. Keep all emitted artifacts in root.
                build_dir = source.parents[3] if language == "RUST" else root
                subprocess.run(compile_args, cwd=build_dir, env=build_env, check=True, timeout=120)
                env[f"MONDRIAN_NATIVE_GUEST_{language}"] = str(output)
            workbench = subprocess.run([
                str(args.workbench_test_binary.resolve(strict=True)), "--ignored",
                "native_provider_to_workbench", "native_compute_provider_to_workbench",
                "signed_native_guest_to_workbench", "native_bundled_provider_to_workbench",
                "--test-threads=1", "--nocapture",
            ], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=180)
            result = workbench.stdout.decode("utf-8", "replace")
            print(result, end="")
            workbench.check_returncode()
            if "test result: ok. 4 passed;" not in result:
                raise RuntimeError("native provider and guest workbench conformance tests did not run")
        listener.setblocking(False)
        try:
            connection, _ = listener.accept()
        except BlockingIOError:
            pass
        else:
            connection.close()
            raise RuntimeError("native provider connected to host loopback")


if __name__ == "__main__":
    main()
