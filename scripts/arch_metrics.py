"""Report workspace dependency boundaries and tracked Rust source indicators."""

import argparse
import collections
import json
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
CORE_FORBIDDEN = {
    "mondrian-app", "mondrian-media", "mondrian-renderer", "mondrian-export",
    "mondrian-timeline", "mondrian-platform", "mondrian-platform-core",
}


def output(*args):
    return subprocess.check_output(args, cwd=ROOT).decode("utf-8")


def forbidden(source, target):
    return (
        (source == "mondrian-core" and (target in CORE_FORBIDDEN or target.startswith("mondrian-ui-")))
        or (source == "mondrian-timeline" and target == "mondrian-effects")
        or (source != "mondrian-app" and target == "mondrian-app")
    )


def violations(packages):
    # Cargo resolves aliases and inherited dependencies. This is the union
    # of declared normal edges across targets, including optional features.
    # A dev or build edge must never bridge two production dependencies.
    edges = {
        package["name"]: sorted({
            dep["name"] for dep in package["dependencies"] if dep["kind"] is None
        })
        for package in packages
    }
    failures = []
    for source in edges:
        # One stable shortest witness per forbidden pair, even through a
        # diamond. External dependencies are leaves in --no-deps metadata.
        pending = collections.deque([(source,)])
        seen = {source}
        while pending:
            path = pending.popleft()
            for target in edges.get(path[-1], ()):
                if target in seen:
                    continue
                seen.add(target)
                route = (*path, target)
                if forbidden(source, target):
                    failures.append(" -> ".join(route))
                if target in edges:
                    pending.append(route)
    return sorted(failures)


def report():
    packages = json.loads(output("cargo", "metadata", "--no-deps", "--locked",
                                 "--format-version", "1"))["packages"]
    paths = output("git", "ls-files", "-z", "--", "crates").split("\0")
    shaders = {p for p in paths if p.endswith(".wgsl") and (ROOT / p).is_file()}
    includes = set()
    sizes = {}
    counts = collections.Counter()
    tests = collections.Counter()
    for path in paths:
        if not path.endswith(".rs") or not (ROOT / path).is_file():
            continue
        source = (ROOT / path).read_text(encoding="utf-8")
        sizes[path] = source.count("\n") + int(bool(source) and not source.endswith("\n"))
        for name in re.findall(r'include_(?:str|bytes)!\s*\(\s*"([^"]+\.wgsl)"', source):
            includes.add(((ROOT / path).parent / name).resolve())
        # These are textual leads for review, including inline tests.
        markers = source.count("#[test]")
        tests[path.split("/")[1]] += markers
        counts["test_markers"] += markers
        if "/tests/" in path:
            counts["integration_test_markers"] += markers
        counts["unwrap_calls"] += source.count(".unwrap()")
        counts["unsafe_blocks"] += len(re.findall(r"\bunsafe\s*\{", source))
        counts["once_lock_constructors"] += source.count("OnceLock::new(")
        counts["static_mutex_declarations"] += len(re.findall(
            r"\bstatic\s+\w+\s*:\s*(?:\w+::)*Mutex\s*<", source))
    return {
        "workspace_packages": len(packages),
        "dependency_violations": violations(packages),
        "tracked_rust_files": len(sizes),
        "files_over_500_lines": sum(n > 500 for n in sizes.values()),
        "files_over_1000_lines": sum(n > 1000 for n in sizes.values()),
        "largest_files": sorted(sizes.items(), key=lambda item: -item[1])[:5],
        "text_matches_including_tests": dict(counts),
        "crate_dirs_without_test_markers": sorted(k for k, v in tests.items() if not v),
        "wgsl_without_literal_include": sorted(p for p in shaders if (ROOT / p).resolve() not in includes),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    metrics = report()
    if args.json:
        print(json.dumps(metrics, indent=2))
    else:
        for key, value in metrics.items():
            print(key.replace("_", " "), value, sep="  ")
    raise SystemExit(int(bool(metrics["dependency_violations"])))
