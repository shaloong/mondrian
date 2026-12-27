# Setup

## Rust

Use the toolchain pinned by [rust-toolchain.toml](../../rust-toolchain.toml)
(currently Rust 1.97.1). Workspace crates inherit the minimum Rust version,
edition 2024, and repository metadata; Cargo uses resolver 3.

Install rustup, then run these commands from the repository. They install the
pinned toolchain and show the active selection without changing your global default:

```bash
rustup toolchain install 1.97.1 --profile minimal --component rustfmt,clippy,llvm-tools-preview,rust-analyzer
rustup show active-toolchain
```

## Native Dependencies

Mondrian depends on:

- FFmpeg libraries via `ffmpeg-next`
- wgpu-supported GPU drivers
- system windowing APIs through winit/wgpu
- cpal audio backend
- OCIO runtime support through `ocio-rs`

On Windows, install a toolchain capable of building native Rust crates and use
`vcpkg install "ffmpeg[zlib,ffmpeg,ffprobe,gpl,x264,x265,aom,nvcodec]:x64-windows"
--recurse --overlay-ports=vcpkg-overlay`. This is the product profile: `zlib`
closes PNG/OpenEXR decode, `ffmpeg`/`ffprobe` provide supervised CLI adapters,
the explicit encoder features match Export's current software backends, and
`nvcodec` enables dynamically loaded NVENC/NVDEC support when a compatible
NVIDIA driver is present. It does not require the CUDA SDK or replace the
primary Windows D3D12 decode/render path.
Release verification also requires the resulting CLI runtime to expose DNxHR
LB/SQ/HQ/HQX/444 with `yuv422p10le`/`gbrp10le`, libx264's
`avcintra-class` with `yuv422p10le`, and the `rawvideo`, `v210`, and `r210`
encoders. Encoder-name presence is not enough: the runtime gate inspects the
encoder help contracts, while Export tests complete real professional
encode/re-probe rows. A build that lacks x264 10-bit 4:2:2 must fail release
verification rather than silently dropping AVC-Intra support.
The repository's `vcpkg-overlay` port builds `x265` with `HIGH_BIT_DEPTH=ON`;
without it the stock port ships an 8-bit-only encoder and HEVC Main10 exports
silently downgrade to 8-bit. A default `ffmpeg:x64-windows` install is not a
supported Mondrian runtime. Ensure those development libraries and tools are
discoverable by the build. The vcpkg
install also provisions `pkgconf`; the bundled OCIO build invokes a
`pkg-config` executable to resolve its own install metadata, so either set
`PKG_CONFIG` to `tools\pkgconf\pkgconf.exe` or place a `pkg-config.exe` copy
on `PATH`.

On Debian/Ubuntu, install the development libraries and runtime dependencies:

```bash
sudo apt-get install -y --no-install-recommends \
  ffmpeg libavcodec-dev libavformat-dev libavfilter-dev \
  libavdevice-dev libswscale-dev libswresample-dev \
  libasound2-dev libdbus-1-dev libxcb1-dev pkg-config \
  fonts-noto-cjk fontconfig
```

`libdbus-1-dev` and `libxcb1-dev` are required because screen capture for
the eyedropper (`xcap`) uses the XDG portal D-Bus API and XCB on Linux.
`fonts-noto-cjk` and `fontconfig` provide the exact default Linux Basic Title
family for title creation, Preview and Export. See [CI native dependencies](ci-native-dependencies.md).
Native extension providers additionally require a usable bubblewrap installation;
see the [Extension guide](../extensions/README.md) for the optional Web runtime.
Check that `pkg-config --modversion libavcodec` reports major 62. If the
distribution ships an older FFmpeg, use the same
[FFmpeg 8 build script](../../scripts/build-linux-ffmpeg.sh) as CI with its
private development prefix. The Linux product recipe provisions pinned NVIDIA
codec headers in its build directory and enables dynamically loaded NVDEC/NVENC
without the CUDA toolkit. Hardware execution still depends on the actual GPU,
driver and media contract. Distribution-provided FFmpeg builds without these
features use the CPU path.

On macOS, use the same FFmpeg major as CI and expose its keg-only prefix:

```bash
brew install ffmpeg@8 pkg-config
ffmpeg_prefix="$(brew --prefix ffmpeg@8)"
export PATH="$ffmpeg_prefix/bin:$PATH"
export PKG_CONFIG_PATH="$ffmpeg_prefix/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
pkg-config --modversion libavcodec # Must report major 62 (FFmpeg 8).
```

On Windows, follow [Windows development](windows-development.md) and activate
`scripts/enter-windows-development.ps1` in each PowerShell 7 terminal. It selects
MSVC, libclang, pkg-config and the matching FFmpeg libraries/tools together.

## Optional Tools

- `cargo-nextest` for faster test runs
- GPU debugging tools for the active backend
- OCIO config files for color-management testing

## Run

```bash
cargo run -p mondrian-app
```
