#!/usr/bin/env python3
"""Build official BSD-3-Clause OpenFX examples and derived host test fixtures."""

import argparse
import json
from pathlib import Path
import platform
import shutil
import subprocess
import urllib.request


SDK_REVISION = "e40728885390ec16276d11e00025de9b4282060c"
EXAMPLES = {"Basic": "basic.cpp", "Rectangle": "rectangle.cpp", "Retimer": "retimer.cpp"}
SUPPORT_LIBRARY = (
    "ofxsCore", "ofxsImageEffect", "ofxsInteract", "ofxsLog", "ofxsMultiThread",
    "ofxsParams", "ofxsProperty", "ofxsPropertyValidation",
)
SUPPORT_HEADERS = (
    "ofxsCore", "ofxsImageEffect", "ofxsInteract", "ofxsLog", "ofxsMemory",
    "ofxsMessage", "ofxsMultiThread", "ofxsParam", "ofxsProcessing",
)


def basic_group_fixture(source, output, fixture):
    text = source.read_text(encoding="utf-8")

    def replace_once(original, replacement):
        nonlocal text
        if text.count(original) != 1:
            raise ValueError(f"Unexpected Basic SDK source near {original!r}")
        text = text.replace(original, replacement, 1)

    if fixture == "disabled":
        label = 'gPropHost->propSetString(props, kOfxPropLabel, 0, "Components");'
        replace_once(label, label + '\n  gPropHost->propSetInt(props, kOfxParamPropEnabled, 0, 0);')
    else:
        group = 'gParamHost->paramDefine(paramSet, kOfxParamTypeGroup, "componentScales", &props);'
        replace_once(
            group,
            'gParamHost->paramDefine(paramSet, kOfxParamTypeGroup, "runtimeOuter", &props);\n'
            '  gPropHost->propSetString(props, kOfxPropLabel, 0, "Runtime Group");\n'
            f'  {group}\n'
            '  gPropHost->propSetString(props, kOfxParamPropParent, 0, "runtimeOuter");',
        )
        for channel in "RGBA":
            leaf = f'setParamEnabledness(effect, "scale{channel}", '
            replace_once(leaf + "perComponentScale);", leaf + "1);")
        leaf = 'setParamEnabledness(effect, "scaleR", 1);'
        if fixture == "nested-enabled":
            update = 'setParamEnabledness(effect, "runtimeOuter", perComponentScale);'
        else:
            update = (
                'OfxParamSetHandle runtimeParams = nullptr;\n'
                '  OfxParamHandle runtimeGroup = nullptr;\n'
                '  OfxPropertySetHandle runtimeProperties = nullptr;\n'
                '  gEffectHost->getParamSet(effect, &runtimeParams);\n'
                '  gParamHost->paramGetHandle(runtimeParams, "runtimeOuter", &runtimeGroup, &runtimeProperties);\n'
                '  gPropHost->propSetInt(runtimeProperties, kOfxParamPropSecret, 0, !perComponentScale);'
            )
        replace_once(leaf, update + '\n  ' + leaf)

    generated = output / f"basic-group-{fixture}.cpp"
    generated.write_text(text, encoding="utf-8")
    return generated


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", required=True, type=Path)
    parser.add_argument("--example", choices=EXAMPLES, default="Basic")
    parser.add_argument(
        "--basic-group-fixture", choices=("disabled", "nested-enabled", "nested-visibility"),
        help="Derive a Basic Group probe for static disable, runtime editability or runtime visibility.",
    )
    parser.add_argument(
        "--source-root",
        type=Path,
        help="Use an existing SDK source directory; its revision is caller supplied.",
    )
    args = parser.parse_args()
    if args.basic_group_fixture and args.example != "Basic":
        parser.error("--basic-group-fixture requires --example Basic")
    output = args.output_dir.resolve()
    output.mkdir(parents=True, exist_ok=True)
    receipt = output / "reference.json"
    receipt.unlink(missing_ok=True)
    uses_support = args.example == "Retimer"
    if uses_support:
        reference_files = (
            "Support/Plugins/Retimer/retimer.cpp",
            *(f"Support/Library/{name}.cpp" for name in SUPPORT_LIBRARY),
            "Support/Library/ofxsSupportPrivate.h",
            *(f"Support/include/{name}.h" for name in SUPPORT_HEADERS),
            "Support/Plugins/include/ofxsProcessing.H",
            "Support/Plugins/include/ofxsImageBlender.H",
            "LICENSE.md",
        )
    else:
        reference_files = (
            f"Examples/{args.example}/{EXAMPLES[args.example]}",
            "Examples/include/ofxUtilities.H",
            "LICENSE.md",
        )
    if args.source_root is None:
        source = output / "source"
        for relative in reference_files:
            url = (
                "https://raw.githubusercontent.com/AcademySoftwareFoundation/"
                f"openfx/{SDK_REVISION}/{relative}"
            )
            with urllib.request.urlopen(url, timeout=30) as response:
                data = response.read(1024 * 1024 + 1)
            if not data or len(data) > 1024 * 1024:
                raise RuntimeError(f"Unexpected SDK reference file size: {relative}")
            target = source / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
        origin = {"revision": SDK_REVISION, "kind": "official pinned source"}
    else:
        source = args.source_root.resolve(strict=True)
        origin = {"kind": "caller-provided source", "path": str(source)}
    for relative in reference_files:
        if not (source / relative).is_file():
            raise FileNotFoundError(source / relative)
    # Keep the upstream license with the lab artifact. No plugin source or binary
    # is added to the product, and caller-provided source is never modified.
    shutil.copy2(source / "LICENSE.md", output / "LICENSE.md")
    include = (
        Path(__file__).resolve().parents[2]
        / "crates/mondrian-app/native/openfx/vendor/include"
    )
    cpp = source / reference_files[0]
    includes = [include]
    if args.basic_group_fixture:
        includes.append(cpp.parent)
        cpp = basic_group_fixture(cpp, output, args.basic_group_fixture)
    cpp_sources = [cpp]
    if uses_support:
        cpp_sources.extend(source / f"Support/Library/{name}.cpp" for name in SUPPORT_LIBRARY)
        includes.extend(source / relative for relative in (
            "Support/include", "Support/Library", "Support/Plugins/include",
        ))
    system = platform.system()
    machine = platform.machine().lower()
    if system == "Darwin":
        architecture = "MacOS"
    else:
        architecture = {
            ("Windows", "amd64"): "Win64",
            ("Windows", "x86_64"): "Win64",
            ("Windows", "x86"): "Win32",
            ("Linux", "x86_64"): "Linux-x86-64",
            ("Linux", "i686"): "Linux-x86",
            ("Linux", "i386"): "Linux-x86",
        }.get((system, machine))
        if architecture is None:
            raise RuntimeError(f"Unsupported OFX bundle architecture: {system}/{machine}")
    bundle = output / f"{args.example}.ofx.bundle"
    native_directory = bundle / "Contents" / architecture
    native_directory.mkdir(parents=True, exist_ok=True)
    plugin = native_directory / f"{args.example}.ofx"
    if system == "Windows":
        compiler = shutil.which("cl")
        command = [
            compiler, "/nologo", "/std:c++17", "/EHsc", "/utf-8", "/O2",
            "/DNDEBUG", "/MD", "/LD", *(f"/I{path}" for path in includes),
            *(str(path) for path in cpp_sources),
            "/link", f"/OUT:{plugin}", f"/IMPLIB:{output / (args.example + '.lib')}",
        ]
    elif system in ("Linux", "Darwin"):
        compiler = shutil.which("c++")
        command = [
            compiler, "-std=c++17", "-O3", "-DNDEBUG", "-fPIC",
            "-bundle" if system == "Darwin" else "-shared",
            *(f"-I{path}" for path in includes), *(str(path) for path in cpp_sources),
            *(["-pthread"] if uses_support else []), "-o", str(plugin),
        ]
    else:
        raise RuntimeError(f"Unsupported native reference platform: {system}")
    if compiler is None:
        raise RuntimeError("Activate the native C++ compiler before building the reference")
    subprocess.run(command, cwd=output, check=True, timeout=120)
    if not plugin.is_file() or plugin.stat().st_size == 0:
        raise RuntimeError("Native reference compiler did not produce a plugin")
    result = {
        "binary": str(plugin),
        "bundle": str(bundle),
        "example": args.example,
        "source": origin,
        "headers": "repository-vendored OpenFX headers; whitespace normalized",
        "support_library": uses_support,
        "platform": system,
        "compiler": compiler,
        "license": "BSD-3-Clause; LICENSE.md retained beside the lab binary",
        "scope": "Reference build only; host compatibility requires the native tests",
    }
    if args.basic_group_fixture:
        result["basic_group_fixture"] = args.basic_group_fixture
    receipt.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
