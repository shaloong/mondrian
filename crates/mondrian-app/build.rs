fn main() {
    println!("cargo:rerun-if-changed=assets/favicon.ico");
    println!("cargo:rerun-if-env-changed=VCPKG_ROOT");
    println!("cargo:rerun-if-env-changed=VCPKG_DEFAULT_TRIPLET");
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-env-changed=PROFILE");
    println!("cargo:rerun-if-env-changed=OPT_LEVEL");
    // Unoptimized window and editor startup frames exceed the MSVC executable
    // default even with an empty inventory. Reserve address space only for the
    // editor. Keep the linker commit size and worker binaries unchanged.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && std::env::var("OPT_LEVEL").as_deref() == Ok("0")
    {
        println!("cargo:rustc-link-arg-bin=mondrian=/STACK:8388608");
    }
    emit_cargo_build_attestation();
    build_openfx_host();

    #[cfg(target_os = "macos")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        build_macos_web_worker();
    }

    #[cfg(target_os = "linux")]
    emit_linux_link_resource_policy();

    #[cfg(target_os = "windows")]
    {
        emit_windows_optional_graphics_link_policy();
        if let Err(err) = embed_windows_icon() {
            println!("cargo:warning=写入 Windows 图标资源失败: {err}");
        }
        if let Err(err) = deploy_windows_runtime_dlls() {
            println!("cargo:warning=部署 Windows 媒体运行时失败: {err}");
        }
    }
}

#[cfg(target_os = "windows")]
fn emit_windows_optional_graphics_link_policy() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    // Native helpers dispatch before renderer initialization. WGPU's optional
    // WGL backend checks LoadLibrary before creating a context, but its static
    // WGL imports otherwise load OpenGL even for headless helper invocations.
    // Keep that backend available while deferring the import until actual use.
    println!("cargo:rustc-link-arg-bin=mondrian=/DELAYLOAD:opengl32.dll");
    println!("cargo:rustc-link-arg-bin=mondrian=delayimp.lib");

    // CPU sessions share the worker with legacy WGL overlays and OpenCL
    // interop. Only those graphics paths need the native function imports.
    for library in ["opengl32.dll", "dxgi.dll", "d3d11.dll"] {
        println!("cargo:rustc-link-arg-bin=mondrian-openfx-worker=/DELAYLOAD:{library}");
    }
    println!("cargo:rustc-link-arg-bin=mondrian-openfx-worker=delayimp.lib");
}

fn build_openfx_host() {
    // The native header also builds in the standalone C++ probes.
    let raster_axis: u16 = include_str!("native/openfx/host/raster_limits.h")
        .lines()
        .find_map(|line| line.strip_prefix("#define MONDRIAN_OPENFX_MAX_RASTER_AXIS "))
        .expect("OpenFX raster axis definition")
        .parse()
        .expect("OpenFX raster axis must be an integer");
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    std::fs::write(
        out_dir.join("openfx_raster_limits.rs"),
        format!("const MAX_FRAME_AXIS: u32 = {raster_axis};\n"),
    )
    .expect("write OpenFX raster limits");

    let vendor = std::path::Path::new("native/openfx/vendor");
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .define("NOMINMAX", None)
        .define("MONDRIAN_OPENFX_RUST_FLOAT_SCAN", None)
        .define("OFX_SUPPORTS_PARAMETRIC", None)
        .define("OFX_SUPPORTS_MULTITHREAD", None);
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // SDK callbacks throw structured status exceptions; unwind their native
        // owners before the C ABI converts a failure into a status code.
        build.flag("/EHsc");
    }
    build.include(vendor.join("include"));
    build.include(vendor.join("host/include"));
    build.include("native/openfx/host");
    build.include(vendor.join("opencl"));
    for name in [
        "ofxhBinary",
        "ofxhClip",
        "ofxhHost",
        "ofxhImageEffect",
        "ofxhImageEffectAPI",
        "ofxhInteract",
        "ofxhMemory",
        "ofxhParam",
        "ofxhPluginAPICache",
        "ofxhPluginCache",
        "ofxhPropertySuite",
        "ofxhUtilities",
    ] {
        build.file(vendor.join("host/src").join(format!("{name}.cpp")));
    }
    for name in [
        "render",
        "opencl_buffers",
        "opencl_gl_bridge",
        "opencl_dx12_bridge",
        "image_clip",
        "effect_instance",
        "host_descriptor",
        "parameter_instance",
        "parametric_parameter",
        "thread_suite",
        "aux_suite",
        "viewer_overlay",
        "legacy_gl_surface",
        "parametric_background",
    ] {
        build.file(format!("native/openfx/host/{name}.cpp"));
    }
    println!("cargo:rerun-if-changed=native/openfx");
    let metal = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos");
    if metal {
        build.define("MONDRIAN_OPENFX_METAL", None);
        if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64") {
            build.file("native/openfx/host/binary_sha256.cpp");
        }
    }
    build.compile("mondrian_openfx_host");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        for library in ["opengl32", "gdi32", "user32", "d3d11", "dxgi"] {
            println!("cargo:rustc-link-lib={library}");
        }
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-lib=dl");
    }
    if metal {
        cc::Build::new()
            .cpp(true)
            .std("c++17")
            .flag("-fobjc-arc")
            .file("native/openfx/host/metal_buffers.mm")
            .compile("mondrian_openfx_metal");
        cc::Build::new()
            .cpp(true)
            .std("c++17")
            .file("native/openfx/host/source_transfer.cpp")
            .compile("mondrian_openfx_source_transfer");
        println!("cargo:rustc-link-lib=bsm");
        println!("cargo:rustc-link-lib=framework=Metal");
        println!("cargo:rustc-link-lib=framework=OpenGL");
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-lib=framework=IOSurface");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
    }
}

#[cfg(target_os = "macos")]
fn build_macos_web_worker() {
    use std::{path::PathBuf, process::Command};
    const SOURCE: &str = "src/app_ui/extensions/web/panel.swift";
    println!("cargo:rerun-if-changed={SOURCE}");
    let architecture = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        other => panic!("Unsupported macOS Web worker architecture: {other:?}"),
    };
    // Match the supported macOS baseline used by the application bundle.
    let target = format!("{architecture}-apple-macosx13.0");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let staged = out_dir.join("mondrian-web-worker");
    let status = Command::new("xcrun")
        .args(["swiftc", "-O", "-target", &target, SOURCE, "-o"])
        .arg(&staged)
        .status()
        .expect("launch Swift compiler for the Web worker");
    assert!(status.success(), "Swift Web worker compilation failed");
    let profile_dir = out_dir.ancestors().nth(3).expect("Cargo profile directory");
    // Rename the complete new executable beside the matching editor. Until
    // compilation succeeds any previous helper remains intact.
    std::fs::rename(&staged, profile_dir.join("mondrian-web-worker"))
        .expect("deploy compiled Swift Web worker");
}

#[cfg(target_os = "linux")]
fn emit_linux_link_resource_policy() {
    // Rust 1.97's Linux GNU target uses bundled lld, whose default is every
    // available hardware thread. App tests, binaries, and examples link the
    // complete product and validation harness, so bound lld itself in addition
    // to Cargo's job count. This changes neither code generation nor runtime
    // behavior.
    println!("cargo:rustc-link-arg-tests=-Wl,--threads=1");
    println!("cargo:rustc-link-arg-bins=-Wl,--threads=1");
    println!("cargo:rustc-link-arg-examples=-Wl,--threads=1");
}

fn emit_cargo_build_attestation() {
    if let Ok(profile) = std::env::var("PROFILE") {
        println!("cargo:rustc-env=MONDRIAN_BUILD_CARGO_PROFILE={profile}");
    }
    if let Ok(opt_level) = std::env::var("OPT_LEVEL") {
        println!("cargo:rustc-env=MONDRIAN_BUILD_RUSTC_OPT_LEVEL={opt_level}");
    }
}

#[cfg(target_os = "windows")]
fn deploy_windows_runtime_dlls() -> Result<(), Box<dyn std::error::Error>> {
    use std::path::PathBuf;

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR is unavailable")?);
    let profile_dir = out_dir
        .ancestors()
        .nth(3)
        .ok_or("OUT_DIR does not have the expected Cargo profile layout")?;
    let runtime_dir = if let Some(ffmpeg_dir) = std::env::var_os("FFMPEG_DIR") {
        PathBuf::from(ffmpeg_dir).join("bin")
    } else if let Some(vcpkg_root) = std::env::var_os("VCPKG_ROOT") {
        let triplet = std::env::var("VCPKG_DEFAULT_TRIPLET").unwrap_or_else(|_| {
            if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64") {
                "arm64-windows".to_owned()
            } else {
                "x64-windows".to_owned()
            }
        });
        PathBuf::from(vcpkg_root).join("installed").join(triplet).join("bin")
    } else {
        return Ok(());
    };

    copy_runtime_dlls(&runtime_dir, profile_dir)
}

#[cfg(target_os = "windows")]
fn copy_runtime_dlls(
    runtime_dir: &std::path::Path,
    profile_dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    if !runtime_dir.is_dir() {
        return Err(format!(
            "runtime directory does not exist: {}",
            runtime_dir.display()
        )
        .into());
    }
    std::fs::create_dir_all(profile_dir)?;
    for entry in std::fs::read_dir(runtime_dir)? {
        let entry = entry?;
        let source = entry.path();
        if source
            .extension()
            .is_none_or(|extension| !extension.eq_ignore_ascii_case("dll"))
        {
            continue;
        }
        let destination = profile_dir.join(entry.file_name());
        if should_copy_runtime_file(&source, &destination)? {
            std::fs::copy(source, destination)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn should_copy_runtime_file(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> std::io::Result<bool> {
    let source_metadata = std::fs::metadata(source)?;
    let Ok(destination_metadata) = std::fs::metadata(destination) else {
        return Ok(true);
    };
    Ok(source_metadata.len() != destination_metadata.len()
        || source_metadata.modified()? > destination_metadata.modified()?)
}

#[cfg(target_os = "windows")]
fn embed_windows_icon() -> Result<(), Box<dyn std::error::Error>> {
    let mut res = winres::WindowsResource::new();
    // Windows AppContainer APIs reject processes that carry no executable
    // manifest. Embed the ordinary asInvoker manifest for the editor, its
    // package workers, and package test binaries.
    res.set_manifest(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="1.0.0.0" processorArchitecture="*" name="Mondrian" type="win32"/>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>"#,
    );
    res.set_icon("assets/favicon.ico");
    res.compile()?;
    // Keep the linker from adding a second default manifest with a different
    // assembly identity; Windows ignores or rejects conflicting manifests.
    println!("cargo:rustc-link-arg=/MANIFEST:NO");
    println!("cargo:rustc-link-arg-tests=/MANIFEST:NO");

    Ok(())
}
