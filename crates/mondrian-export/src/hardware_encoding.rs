//! Device-qualified hardware video-encoder admission.
//!
//! FFmpeg's encoder registry only proves that an implementation was compiled
//! in. Mondrian admits a hardware backend only after it matches the active
//! renderer adapter vendor and completes a bounded real encode using the exact
//! codec profile, output pixel format, raster, cadence and coding structure.
//! Generic Export feeds a CPU rawvideo
//! pipe, so a selected hardware backend still performs one CPU-to-encoder
//! upload. Platform resident routes publish separate same-device diagnostics.

use crate::preset::{H264Profile, HevcProfile, VideoCodecConfig, VideoRateControl};
use crate::video_encoding::ResolvedVideoCodingStructure;
use mondrian_core::ExecutionCancellationToken;
use mondrian_media::FfmpegCommand as Command;
use mondrian_media::{run_supervised_command, SupervisedProcessPolicy, SupervisedStreamCapture};
use std::time::{Duration, Instant};

const NVIDIA_VENDOR_ID: u32 = 0x10de;
const INTEL_VENDOR_ID: u32 = 0x8086;
const AMD_VENDOR_ID: u32 = 0x1002;
const ENCODER_PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// How rendered pictures cross into the selected video encoder.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportVideoEncoderFrameTransport {
    /// Renderer output is read back and written to FFmpeg as CPU rawvideo.
    CpuRawvideoPipe,
    /// Renderer and encoder exchange exact-device GPU surfaces without host pixels.
    SameDeviceGpuSurface,
}

/// Result of hardware-encoder admission for one immutable export attempt.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportHardwareEncoderAdmission {
    /// The selected codec has no applicable opportunistic hardware candidate.
    NotApplicable,
    /// Exact authored HDR metadata requires the proven software lowering.
    BypassedForExactStaticHdrMetadata,
    /// No active renderer adapter identity was available to bind a candidate.
    NoActiveRendererAdapter,
    /// The active renderer adapter vendor has no candidate for this codec.
    NoCandidateForAdapter,
    /// The candidate completed the bounded real encode probe.
    ProbePassed,
    /// The candidate failed its bounded real encode probe and software won.
    ProbeFailed,
    /// A same-device resident encoder session opened on the renderer device.
    SameDeviceSessionOpened,
}

/// Stable encoder implementation recorded without reconstructing FFmpeg policy.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportVideoEncoderImplementation {
    /// FFmpeg libx264 software encoder.
    Libx264,
    /// FFmpeg libx265 software encoder.
    Libx265,
    /// FFmpeg libaom AV1 software encoder.
    LibaomAv1,
    /// FFmpeg prores_ks software encoder.
    ProResKs,
    /// FFmpeg VideoToolbox ProRes encoder with software fallback disabled.
    ProResVideoToolbox,
    /// FFmpeg GIF encoder.
    Gif,
    /// Qualified professional mezzanine adapter.
    Professional,
    /// NVIDIA NVENC.
    NvidiaNvenc,
    /// Intel Quick Sync Video.
    IntelQsv,
    /// AMD Advanced Media Framework.
    AmdAmf,
    /// In-process FFmpeg D3D12VA HEVC encoder.
    HevcD3d12Va,
    /// Owned public VideoToolbox HEVC session on native Metal IOSurfaces.
    HevcVideoToolbox,
    /// Owned public VideoToolbox H.264 High session on native Metal IOSurfaces.
    H264VideoToolbox,
}

/// Stable renderer backend bound to hardware-encoder candidate admission.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportVideoEncoderRendererBackend {
    /// Vulkan renderer backend.
    Vulkan,
    /// Direct3D 12 renderer backend.
    Dx12,
    /// Metal renderer backend.
    Metal,
    /// OpenGL renderer backend.
    Gl,
    /// Browser WebGPU backend.
    BrowserWebGpu,
    /// Backend outside the stable set known to this schema.
    Other,
}

/// Encoder selection and physical frame-boundary evidence for one export attempt.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ExportVideoEncoderDiagnostics {
    /// Exact FFmpeg encoder implementation selected for the final command.
    pub selected_encoder: ExportVideoEncoderImplementation,
    /// Whether the selected implementation executes on a hardware video engine.
    pub hardware_selected: bool,
    /// How every rendered picture crosses into the selected encoder.
    pub frame_transport: ExportVideoEncoderFrameTransport,
    /// Admission disposition for the hardware candidate.
    pub hardware_admission: ExportHardwareEncoderAdmission,
    /// Candidate implementation that was actually probed, when one existed.
    pub hardware_candidate: Option<ExportVideoEncoderImplementation>,
    /// PCI vendor identifier of the bound renderer adapter.
    pub renderer_adapter_vendor: Option<u32>,
    /// PCI device identifier of the bound renderer adapter.
    pub renderer_adapter_device: Option<u32>,
    /// Renderer backend used by the bound adapter.
    pub renderer_adapter_backend: Option<ExportVideoEncoderRendererBackend>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedVideoEncoderSelection {
    pub(crate) encoder: ResolvedVideoEncoder,
    pub(crate) diagnostics: ExportVideoEncoderDiagnostics,
}

/// Concrete encoder selected for one immutable export attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolvedVideoEncoder {
    Libx264,
    Libx265,
    LibaomAv1,
    ProResKs,
    ProResVideoToolbox,
    Gif,
    Professional(crate::mezzanine::MezzanineEncoderAdapter),
    NvidiaNvenc,
    IntelQsv,
    AmdAmf,
}

impl ResolvedVideoEncoder {
    /// Return whether encoded frames execute on a hardware video engine.
    pub(crate) const fn is_hardware(self) -> bool {
        matches!(
            self,
            Self::NvidiaNvenc | Self::IntelQsv | Self::AmdAmf | Self::ProResVideoToolbox
        )
    }

    const fn diagnostic_implementation(self) -> ExportVideoEncoderImplementation {
        match self {
            Self::Libx264 => ExportVideoEncoderImplementation::Libx264,
            Self::Libx265 => ExportVideoEncoderImplementation::Libx265,
            Self::LibaomAv1 => ExportVideoEncoderImplementation::LibaomAv1,
            Self::ProResKs => ExportVideoEncoderImplementation::ProResKs,
            Self::ProResVideoToolbox => ExportVideoEncoderImplementation::ProResVideoToolbox,
            Self::Gif => ExportVideoEncoderImplementation::Gif,
            Self::Professional(_) => ExportVideoEncoderImplementation::Professional,
            Self::NvidiaNvenc => ExportVideoEncoderImplementation::NvidiaNvenc,
            Self::IntelQsv => ExportVideoEncoderImplementation::IntelQsv,
            Self::AmdAmf => ExportVideoEncoderImplementation::AmdAmf,
        }
    }

    pub(crate) const fn ffmpeg_name(self, codec: &VideoCodecConfig) -> &'static str {
        match (self, codec) {
            (Self::Libx264, VideoCodecConfig::H264 { .. }) => "libx264",
            (Self::Libx265, VideoCodecConfig::Hevc { .. }) => "libx265",
            (Self::LibaomAv1, VideoCodecConfig::Av1 { .. }) => "libaom-av1",
            (Self::ProResKs, VideoCodecConfig::ProRes { .. }) => "prores_ks",
            (Self::ProResVideoToolbox, VideoCodecConfig::ProRes { .. }) => "prores_videotoolbox",
            (Self::Gif, VideoCodecConfig::Gif { .. }) => "gif",
            (Self::Professional(adapter), _) => adapter.ffmpeg_name(),
            (Self::NvidiaNvenc, VideoCodecConfig::H264 { .. }) => "h264_nvenc",
            (Self::NvidiaNvenc, VideoCodecConfig::Hevc { .. }) => "hevc_nvenc",
            (Self::IntelQsv, VideoCodecConfig::H264 { .. }) => "h264_qsv",
            (Self::IntelQsv, VideoCodecConfig::Hevc { .. }) => "hevc_qsv",
            (Self::AmdAmf, VideoCodecConfig::H264 { .. }) => "h264_amf",
            (Self::AmdAmf, VideoCodecConfig::Hevc { .. }) => "hevc_amf",
            _ => "invalid-encoder-contract",
        }
    }
}

/// Runtime adapter evidence used to qualify hardware encoder candidates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ActiveGraphicsAdapterIdentity {
    pub(crate) name: String,
    pub(crate) vendor: u32,
    pub(crate) device: u32,
    pub(crate) backend: String,
}

impl From<&wgpu::AdapterInfo> for ActiveGraphicsAdapterIdentity {
    fn from(info: &wgpu::AdapterInfo) -> Self {
        Self {
            name: info.name.clone(),
            vendor: info.vendor,
            device: info.device,
            backend: format!("{:?}", info.backend),
        }
    }
}

impl VideoCodecConfig {
    fn requires_twelve_bit_prores(&self) -> bool {
        matches!(self, Self::ProRes { profile } if profile.is_4444())
    }

    /// Whether this build lacks a route to encode new frames for this codec.
    /// A negative result still needs the ordinary device and signal probes.
    /// An exact stream copy does not require an encoder.
    pub fn lacks_platform_encoder(&self) -> bool {
        self.requires_twelve_bit_prores() && !cfg!(target_os = "macos")
    }
}

/// Resolve the preferred encoder. Hardware is an opportunistic acceleration,
/// never an unproved alias for the software delivery contract.
pub(crate) fn resolve_video_encoder(
    delivery: &crate::delivery::ResolvedExportDeliveryContract,
    adapter: Option<&ActiveGraphicsAdapterIdentity>,
    static_hdr_metadata: bool,
    cancellation: &ExecutionCancellationToken,
) -> mondrian_core::Result<ResolvedVideoEncoderSelection> {
    let crate::delivery::ResolvedExportArtifactEncoding::MediaFile { video: codec, .. } =
        &delivery.artifact
    else {
        return Err(mondrian_core::MondrianError::Other(anyhow::anyhow!(
            "video encoder admission requires a media-file delivery"
        )));
    };
    resolve_video_encoder_with_probe(
        codec,
        adapter,
        static_hdr_metadata,
        cancellation,
        mondrian_media::ffmpeg_command,
        |command, candidate| probe_encoder(command, candidate, codec, delivery, cancellation),
    )
}

fn resolve_video_encoder_with_probe(
    codec: &VideoCodecConfig,
    adapter: Option<&ActiveGraphicsAdapterIdentity>,
    static_hdr_metadata: bool,
    cancellation: &ExecutionCancellationToken,
    command: impl FnOnce() -> Result<Command, mondrian_media::FfmpegCommandError>,
    probe: impl FnOnce(&mut Command, ResolvedVideoEncoder) -> mondrian_core::Result<()>,
) -> mondrian_core::Result<ResolvedVideoEncoderSelection> {
    if cancellation.is_canceled() {
        return Err(mondrian_core::MondrianError::Cancelled);
    }
    let software = software_encoder(codec);
    let requires_twelve_bit_prores = codec.requires_twelve_bit_prores();
    if static_hdr_metadata {
        if requires_twelve_bit_prores {
            return Err(mondrian_core::MondrianError::Other(anyhow::anyhow!(
                "authored static HDR metadata has no qualified 12-bit ProRes 4444 lowering"
            )));
        }
        tracing::info!(
            encoder = software.ffmpeg_name(codec),
            "hardware encoder bypassed because authored static HDR metadata has an exact libx265 lowering only"
        );
        return Ok(selection(
            software,
            adapter,
            None,
            ExportHardwareEncoderAdmission::BypassedForExactStaticHdrMetadata,
        ));
    }
    let Some(adapter) = adapter else {
        if requires_twelve_bit_prores {
            return Err(mondrian_core::MondrianError::Other(anyhow::anyhow!(
                "12-bit ProRes 4444 requires an observed capable encoder; prores_ks only accepts 10-bit input"
            )));
        }
        tracing::info!(
            encoder = software.ffmpeg_name(codec),
            "hardware encoder unavailable because no active renderer adapter evidence was acquired"
        );
        return Ok(selection(
            software,
            None,
            None,
            ExportHardwareEncoderAdmission::NoActiveRendererAdapter,
        ));
    };
    let candidate = if requires_twelve_bit_prores
        && !codec.lacks_platform_encoder()
        && adapter.backend == "Metal"
    {
        Some(ResolvedVideoEncoder::ProResVideoToolbox)
    } else {
        hardware_candidate(codec, adapter.vendor)
    };
    let Some(candidate) = candidate else {
        if requires_twelve_bit_prores {
            return Err(mondrian_core::MondrianError::Other(anyhow::anyhow!(
                "12-bit ProRes 4444 requires a capable encoder on the active renderer platform; prores_ks only accepts 10-bit input"
            )));
        }
        let admission = if matches!(
            codec,
            VideoCodecConfig::H264 { .. } | VideoCodecConfig::Hevc { .. }
        ) {
            ExportHardwareEncoderAdmission::NoCandidateForAdapter
        } else {
            ExportHardwareEncoderAdmission::NotApplicable
        };
        return Ok(selection(software, Some(adapter), None, admission));
    };
    // Failed identity admission is fatal, not evidence of an unsupported GPU.
    let mut command = command()?;
    match probe(&mut command, candidate) {
        Err(error)
            if mondrian_media::FfmpegCommandError::is_cause_of(&error)
                || matches!(&error, mondrian_core::MondrianError::Other(source)
                    if source.downcast_ref::<mondrian_media::SupervisedProcessError>()
                        .is_some_and(|error| error.has_cleanup_failure())) =>
        {
            Err(error)
        }
        _ if cancellation.is_canceled() => Err(mondrian_core::MondrianError::Cancelled),
        Ok(()) => {
            tracing::info!(
                encoder = candidate.ffmpeg_name(codec),
                adapter_name = adapter.name,
                adapter_vendor = format_args!("{:#06x}", adapter.vendor),
                adapter_device = format_args!("{:#06x}", adapter.device),
                adapter_backend = adapter.backend,
                hardware = candidate.is_hardware(),
                cpu_to_encoder_uploads_per_frame = 1,
                "admitted hardware export encoder after bounded real encode probe"
            );
            Ok(selection(
                candidate,
                Some(adapter),
                Some(candidate),
                ExportHardwareEncoderAdmission::ProbePassed,
            ))
        }
        Err(error @ mondrian_core::MondrianError::Cancelled) => Err(error),
        Err(error) => {
            if requires_twelve_bit_prores {
                return Err(mondrian_core::MondrianError::Other(anyhow::anyhow!(
                    "12-bit ProRes 4444 VideoToolbox admission failed; refusing 10-bit prores_ks fallback: {error}"
                )));
            }
            tracing::warn!(
                encoder = candidate.ffmpeg_name(codec),
                fallback_encoder = software.ffmpeg_name(codec),
                adapter_name = adapter.name,
                reason = %error,
                "hardware encoder probe failed; using proven software fallback"
            );
            Ok(selection(
                software,
                Some(adapter),
                Some(candidate),
                ExportHardwareEncoderAdmission::ProbeFailed,
            ))
        }
    }
}

fn selection(
    selected: ResolvedVideoEncoder,
    adapter: Option<&ActiveGraphicsAdapterIdentity>,
    candidate: Option<ResolvedVideoEncoder>,
    hardware_admission: ExportHardwareEncoderAdmission,
) -> ResolvedVideoEncoderSelection {
    ResolvedVideoEncoderSelection {
        encoder: selected,
        diagnostics: ExportVideoEncoderDiagnostics {
            selected_encoder: selected.diagnostic_implementation(),
            hardware_selected: selected.is_hardware(),
            frame_transport: ExportVideoEncoderFrameTransport::CpuRawvideoPipe,
            hardware_admission,
            hardware_candidate: candidate.map(ResolvedVideoEncoder::diagnostic_implementation),
            renderer_adapter_vendor: adapter.map(|adapter| adapter.vendor),
            renderer_adapter_device: adapter.map(|adapter| adapter.device),
            renderer_adapter_backend: adapter.map(renderer_backend),
        },
    }
}

fn renderer_backend(adapter: &ActiveGraphicsAdapterIdentity) -> ExportVideoEncoderRendererBackend {
    match adapter.backend.as_str() {
        "Vulkan" => ExportVideoEncoderRendererBackend::Vulkan,
        "Dx12" => ExportVideoEncoderRendererBackend::Dx12,
        "Metal" => ExportVideoEncoderRendererBackend::Metal,
        "Gl" => ExportVideoEncoderRendererBackend::Gl,
        "BrowserWebGpu" => ExportVideoEncoderRendererBackend::BrowserWebGpu,
        _ => ExportVideoEncoderRendererBackend::Other,
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn resident_hevc_d3d12_diagnostics(
    adapter: Option<&ActiveGraphicsAdapterIdentity>,
) -> ExportVideoEncoderDiagnostics {
    ExportVideoEncoderDiagnostics {
        selected_encoder: ExportVideoEncoderImplementation::HevcD3d12Va,
        hardware_selected: true,
        frame_transport: ExportVideoEncoderFrameTransport::SameDeviceGpuSurface,
        hardware_admission: ExportHardwareEncoderAdmission::SameDeviceSessionOpened,
        hardware_candidate: Some(ExportVideoEncoderImplementation::HevcD3d12Va),
        renderer_adapter_vendor: adapter.map(|adapter| adapter.vendor),
        renderer_adapter_device: adapter.map(|adapter| adapter.device),
        renderer_adapter_backend: adapter.map(renderer_backend),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn resident_hevc_cuda_diagnostics(
    adapter: Option<&ActiveGraphicsAdapterIdentity>,
) -> ExportVideoEncoderDiagnostics {
    ExportVideoEncoderDiagnostics {
        selected_encoder: ExportVideoEncoderImplementation::NvidiaNvenc,
        hardware_selected: true,
        frame_transport: ExportVideoEncoderFrameTransport::SameDeviceGpuSurface,
        hardware_admission: ExportHardwareEncoderAdmission::SameDeviceSessionOpened,
        hardware_candidate: Some(ExportVideoEncoderImplementation::NvidiaNvenc),
        renderer_adapter_vendor: adapter.map(|adapter| adapter.vendor),
        renderer_adapter_device: adapter.map(|adapter| adapter.device),
        renderer_adapter_backend: adapter.map(renderer_backend),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn resident_videotoolbox_diagnostics(
    codec: mondrian_media::ResidentEncodeCodec,
    adapter: Option<&ActiveGraphicsAdapterIdentity>,
    hardware_observed: bool,
) -> ExportVideoEncoderDiagnostics {
    let selected_encoder = match codec {
        mondrian_media::ResidentEncodeCodec::Hevc => {
            ExportVideoEncoderImplementation::HevcVideoToolbox
        }
        mondrian_media::ResidentEncodeCodec::H264High => {
            ExportVideoEncoderImplementation::H264VideoToolbox
        }
    };
    ExportVideoEncoderDiagnostics {
        selected_encoder,
        hardware_selected: hardware_observed,
        frame_transport: ExportVideoEncoderFrameTransport::SameDeviceGpuSurface,
        hardware_admission: ExportHardwareEncoderAdmission::SameDeviceSessionOpened,
        hardware_candidate: Some(selected_encoder),
        renderer_adapter_vendor: adapter.map(|adapter| adapter.vendor),
        renderer_adapter_device: adapter.map(|adapter| adapter.device),
        renderer_adapter_backend: adapter.map(renderer_backend),
    }
}

pub(crate) const fn software_encoder(codec: &VideoCodecConfig) -> ResolvedVideoEncoder {
    match codec {
        VideoCodecConfig::H264 { .. } => ResolvedVideoEncoder::Libx264,
        VideoCodecConfig::Hevc { .. } => ResolvedVideoEncoder::Libx265,
        VideoCodecConfig::Av1 { .. } => ResolvedVideoEncoder::LibaomAv1,
        VideoCodecConfig::ProRes { .. } => ResolvedVideoEncoder::ProResKs,
        VideoCodecConfig::DnxHr { .. }
        | VideoCodecConfig::AvcIntra { .. }
        | VideoCodecConfig::Uncompressed { .. } => {
            let Some(contract) = crate::mezzanine::professional_mezzanine_contract(codec) else {
                panic!("professional codec must resolve an encoder Adapter");
            };
            ResolvedVideoEncoder::Professional(contract.adapter)
        }
        VideoCodecConfig::Gif { .. } => ResolvedVideoEncoder::Gif,
    }
}

const fn hardware_candidate(
    codec: &VideoCodecConfig,
    adapter_vendor: u32,
) -> Option<ResolvedVideoEncoder> {
    if !matches!(
        codec,
        VideoCodecConfig::H264 { .. } | VideoCodecConfig::Hevc { .. }
    ) {
        return None;
    }
    match adapter_vendor {
        NVIDIA_VENDOR_ID => Some(ResolvedVideoEncoder::NvidiaNvenc),
        INTEL_VENDOR_ID => Some(ResolvedVideoEncoder::IntelQsv),
        AMD_VENDOR_ID => Some(ResolvedVideoEncoder::AmdAmf),
        _ => None,
    }
}

fn probe_encoder(
    command: &mut Command,
    encoder: ResolvedVideoEncoder,
    codec: &VideoCodecConfig,
    delivery: &crate::delivery::ResolvedExportDeliveryContract,
    cancellation: &ExecutionCancellationToken,
) -> mondrian_core::Result<()> {
    configure_encoder_probe(command, encoder, codec, delivery);
    let output = run_supervised_command(
        command,
        None,
        SupervisedProcessPolicy {
            stdout: SupervisedStreamCapture::Drain,
            stderr: SupervisedStreamCapture::Tail { limit_bytes: 32 * 1024 },
            deadline: Instant::now().checked_add(ENCODER_PROBE_TIMEOUT),
            ..SupervisedProcessPolicy::default()
        },
        cancellation,
    )
    .map_err(|error| mondrian_core::MondrianError::Other(anyhow::Error::new(error)))?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(mondrian_core::MondrianError::Other(anyhow::anyhow!(
        if detail.is_empty() {
            format!("probe exited with {}", output.status)
        } else {
            detail
        }
    )))
}

fn configure_encoder_probe(
    command: &mut Command,
    encoder: ResolvedVideoEncoder,
    codec: &VideoCodecConfig,
    delivery: &crate::delivery::ResolvedExportDeliveryContract,
) {
    command
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-f")
        .arg("lavfi")
        .arg("-i")
        .arg(format!(
            "color=c=black:s={}x{}:r={}/{},trim=end_frame=1",
            delivery.resolution.width,
            delivery.resolution.height,
            delivery.frame_rate.num,
            delivery.frame_rate.den,
        ))
        .arg("-frames:v")
        .arg("1")
        .arg("-an")
        .arg("-pix_fmt")
        .arg(delivery.pixel_format);
    apply_video_encoder_args(command, codec, delivery.video_coding, encoder);
    command.arg("-f").arg("null").arg("-");
}

pub(crate) fn apply_video_encoder_args(
    command: &mut Command,
    codec: &VideoCodecConfig,
    coding: ResolvedVideoCodingStructure,
    encoder: ResolvedVideoEncoder,
) {
    if matches!(encoder, ResolvedVideoEncoder::Professional(_)) {
        let applied = crate::mezzanine::apply_professional_mezzanine_encoder_args(command, codec);
        debug_assert!(
            applied,
            "professional encoder selected for non-professional codec"
        );
        apply_coding_structure(command, coding);
        return;
    }
    command.arg("-c:v").arg(encoder.ffmpeg_name(codec));
    match encoder {
        ResolvedVideoEncoder::Libx264 | ResolvedVideoEncoder::Libx265 => {
            command.arg("-preset").arg("medium");
            apply_profile(command, codec);
            apply_software_quality(command, codec);
        }
        ResolvedVideoEncoder::NvidiaNvenc => {
            command.arg("-preset").arg("p4").arg("-tune").arg("hq");
            apply_profile(command, codec);
            apply_nvenc_quality(command, codec);
        }
        ResolvedVideoEncoder::IntelQsv => {
            command.arg("-preset").arg("medium");
            apply_profile(command, codec);
            apply_qsv_quality(command, codec);
        }
        ResolvedVideoEncoder::AmdAmf => {
            command.arg("-quality").arg("balanced");
            apply_profile(command, codec);
            apply_amf_quality(command, codec);
        }
        ResolvedVideoEncoder::LibaomAv1 => {
            command.arg("-profile:v").arg("0").arg("-b:v").arg("0");
            apply_software_quality(command, codec);
        }
        ResolvedVideoEncoder::ProResKs | ResolvedVideoEncoder::ProResVideoToolbox => {
            if let VideoCodecConfig::ProRes { profile } = codec {
                command.arg("-profile:v").arg(super::queue::prores_profile_variant(*profile));
            }
            if encoder == ResolvedVideoEncoder::ProResVideoToolbox {
                command.arg("-allow_sw").arg("0");
            }
        }
        ResolvedVideoEncoder::Gif => {}
        ResolvedVideoEncoder::Professional(_) => unreachable!("handled above"),
    }
    apply_coding_structure(command, coding);
}

fn apply_profile(command: &mut Command, codec: &VideoCodecConfig) {
    let profile = match codec {
        VideoCodecConfig::H264 { profile: H264Profile::High, .. } => "high",
        VideoCodecConfig::Hevc { profile: HevcProfile::Main, .. } => "main",
        VideoCodecConfig::Hevc { profile: HevcProfile::Main10, .. } => "main10",
        VideoCodecConfig::Av1 { .. }
        | VideoCodecConfig::ProRes { .. }
        | VideoCodecConfig::DnxHr { .. }
        | VideoCodecConfig::AvcIntra { .. }
        | VideoCodecConfig::Uncompressed { .. }
        | VideoCodecConfig::Gif { .. } => return,
    };
    command.arg("-profile:v").arg(profile);
}

fn codec_rate_control(codec: &VideoCodecConfig) -> Option<VideoRateControl> {
    match codec {
        VideoCodecConfig::H264 { rate_control, .. }
        | VideoCodecConfig::Hevc { rate_control, .. }
        | VideoCodecConfig::Av1 { rate_control, .. } => Some(*rate_control),
        VideoCodecConfig::ProRes { .. }
        | VideoCodecConfig::DnxHr { .. }
        | VideoCodecConfig::AvcIntra { .. }
        | VideoCodecConfig::Uncompressed { .. }
        | VideoCodecConfig::Gif { .. } => None,
    }
}

fn apply_software_quality(command: &mut Command, codec: &VideoCodecConfig) {
    let Some(rate) = codec_rate_control(codec) else {
        return;
    };
    command.arg("-crf").arg(rate.crf.to_string());
    apply_vbv(command, rate);
}

fn apply_nvenc_quality(command: &mut Command, codec: &VideoCodecConfig) {
    let Some(rate) = codec_rate_control(codec) else {
        return;
    };
    command
        .arg("-rc")
        .arg("vbr")
        .arg("-cq")
        .arg(rate.crf.to_string())
        .arg("-b:v")
        .arg("0");
    apply_vbv(command, rate);
}

fn apply_qsv_quality(command: &mut Command, codec: &VideoCodecConfig) {
    let Some(rate) = codec_rate_control(codec) else {
        return;
    };
    command.arg("-global_quality").arg(rate.crf.to_string()).arg("-b:v").arg("0");
    apply_vbv(command, rate);
}

fn apply_amf_quality(command: &mut Command, codec: &VideoCodecConfig) {
    let Some(rate) = codec_rate_control(codec) else {
        return;
    };
    command
        .arg("-rc")
        .arg("qvbr")
        .arg("-qvbr_quality_level")
        .arg(rate.crf.to_string());
    apply_vbv(command, rate);
}

fn apply_vbv(command: &mut Command, rate: VideoRateControl) {
    if let (Some(max_bitrate), Some(buffer_size)) = (rate.max_bitrate_kbps, rate.buffer_size_kbits)
    {
        command
            .arg("-maxrate")
            .arg(format!("{max_bitrate}k"))
            .arg("-bufsize")
            .arg(format!("{buffer_size}k"));
    }
}

fn apply_coding_structure(command: &mut Command, coding: ResolvedVideoCodingStructure) {
    match coding {
        ResolvedVideoCodingStructure::H26xLongGop {
            keyframe_interval_frames,
            max_b_frames,
            closed_gop,
            scene_cut: _,
        } => {
            command
                .arg("-g")
                .arg(keyframe_interval_frames.to_string())
                .arg("-keyint_min")
                .arg(keyframe_interval_frames.to_string())
                .arg("-bf")
                .arg(max_b_frames.to_string())
                .arg("-flags")
                .arg(if closed_gop { "+cgop" } else { "-cgop" });
        }
        ResolvedVideoCodingStructure::Av1RandomAccess {
            keyframe_interval_frames,
            lookahead_frames,
        } => {
            command
                .arg("-g")
                .arg(keyframe_interval_frames.to_string())
                .arg("-lag-in-frames")
                .arg(lookahead_frames.to_string());
        }
        ResolvedVideoCodingStructure::IntraOnly => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::{ProResProfile, VideoRateControl};

    fn h264() -> VideoCodecConfig {
        VideoCodecConfig::H264 {
            profile: H264Profile::High,
            rate_control: VideoRateControl::constant_quality(18),
        }
    }

    fn prores_xq() -> VideoCodecConfig {
        VideoCodecConfig::ProRes { profile: ProResProfile::FourFourFourFourXq }
    }

    #[test]
    fn probe_uses_frozen_raster_exact_cadence_and_coding_instead_of_a_reference_encode() {
        for (width, height, rate, expected_source) in [
            (
                16,
                16,
                mondrian_core::Rational::FPS_25,
                "color=c=black:s=16x16:r=25/1,trim=end_frame=1",
            ),
            (
                1920,
                1080,
                mondrian_core::Rational::new(30_000, 1_001),
                "color=c=black:s=1920x1080:r=30000/1001,trim=end_frame=1",
            ),
        ] {
            let mut preset = crate::preset::ExportPreset::h264_aac_sdr_1080p();
            preset.resolution = Some(crate::preset::Resolution { width, height });
            preset.frame_rate = crate::preset::ExportParameter::Explicit(rate);
            let mut delivery = crate::delivery::resolve_export_delivery(
                &preset,
                &mondrian_timeline::sequence::SequenceSettings::default(),
                &mondrian_core::ProjectColorEnvironment::default(),
            )
            .unwrap();
            delivery.video_coding = ResolvedVideoCodingStructure::H26xLongGop {
                keyframe_interval_frames: 17,
                max_b_frames: 1,
                closed_gop: true,
                scene_cut: crate::video_encoding::VideoSceneCutPolicy::Disabled,
            };
            let crate::delivery::ResolvedExportArtifactEncoding::MediaFile { video, .. } =
                &delivery.artifact
            else {
                unreachable!()
            };
            let mut command = Command::new("protocol-only-not-spawned");
            configure_encoder_probe(
                &mut command,
                ResolvedVideoEncoder::NvidiaNvenc,
                video,
                &delivery,
            );
            let args: Vec<_> =
                command.get_args().map(|v| v.to_string_lossy().into_owned()).collect();
            for pair in [
                ["-i", expected_source],
                ["-g", "17"],
                ["-bf", "1"],
                ["-pix_fmt", "yuv420p"],
                ["-frames:v", "1"],
            ] {
                assert!(args.windows(2).any(|actual| actual == pair), "{args:?}");
            }
        }
    }

    #[test]
    fn twelve_bit_prores_never_selects_the_ten_bit_software_encoder() {
        let error = resolve_video_encoder_with_probe(
            &prores_xq(),
            None,
            false,
            &ExecutionCancellationToken::new(),
            || panic!("an absent adapter must not start a probe"),
            |_, _| panic!("an absent adapter must not encode"),
        )
        .expect_err("12-bit ProRes requires a capable encoder");
        assert!(error.to_string().contains("prores_ks only accepts 10-bit input"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn metal_prores_xq_requires_a_successful_hardware_only_probe() {
        let adapter = ActiveGraphicsAdapterIdentity {
            name: "protocol-only Metal adapter".to_owned(),
            vendor: 0,
            device: 0,
            backend: "Metal".to_owned(),
        };
        let selected = resolve_video_encoder_with_probe(
            &prores_xq(),
            Some(&adapter),
            false,
            &ExecutionCancellationToken::new(),
            || Ok(Command::new("protocol-only-not-spawned")),
            |_, candidate| {
                assert_eq!(candidate, ResolvedVideoEncoder::ProResVideoToolbox);
                Ok(())
            },
        )
        .expect("hardware-only VideoToolbox probe passed");
        assert_eq!(selected.encoder, ResolvedVideoEncoder::ProResVideoToolbox);
        assert_eq!(
            selected.diagnostics.hardware_admission,
            ExportHardwareEncoderAdmission::ProbePassed
        );
        assert_eq!(
            selected.diagnostics.frame_transport,
            ExportVideoEncoderFrameTransport::CpuRawvideoPipe
        );

        let error = resolve_video_encoder_with_probe(
            &prores_xq(),
            Some(&adapter),
            false,
            &ExecutionCancellationToken::new(),
            || Ok(Command::new("protocol-only-not-spawned")),
            |_, _| {
                Err(mondrian_core::MondrianError::Other(anyhow::anyhow!(
                    "no hardware encoder"
                )))
            },
        )
        .expect_err("failed hardware probe must not silently choose prores_ks");
        assert!(error.to_string().contains("refusing 10-bit prores_ks fallback"));

        let mut command = Command::new("ffmpeg");
        apply_video_encoder_args(
            &mut command,
            &prores_xq(),
            ResolvedVideoCodingStructure::IntraOnly,
            ResolvedVideoEncoder::ProResVideoToolbox,
        );
        let args = command
            .get_args()
            .map(|value| value.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(args.windows(2).any(|pair| pair == ["-c:v", "prores_videotoolbox"]));
        assert!(args.windows(2).any(|pair| pair == ["-profile:v", "5"]));
        assert!(args.windows(2).any(|pair| pair == ["-allow_sw", "0"]));
    }

    fn test_adapter() -> ActiveGraphicsAdapterIdentity {
        ActiveGraphicsAdapterIdentity {
            name: "protocol-only adapter".to_owned(),
            vendor: NVIDIA_VENDOR_ID,
            device: 0,
            backend: "test".to_owned(),
        }
    }

    #[cfg(feature = "validation")]
    #[test]
    fn command_admission_failure_does_not_probe_or_select_software() {
        let result = resolve_video_encoder_with_probe(
            &h264(),
            Some(&test_adapter()),
            false,
            &ExecutionCancellationToken::new(),
            || Err(mondrian_media::QualifiedFfmpegToolchainError::CapsuleNamespaceChanged.into()),
            |_, _| panic!("an unadmitted command must not reach the encoder probe"),
        );
        let error = result.expect_err("must not return a software encoder");
        let mondrian_core::MondrianError::Other(source) = error else {
            panic!("typed admission cause");
        };
        assert!(source.is::<mondrian_media::FfmpegCommandError>());
    }

    #[test]
    fn admitted_but_unsupported_hardware_retains_software_fallback() {
        let selected = resolve_video_encoder_with_probe(
            &h264(),
            Some(&test_adapter()),
            false,
            &ExecutionCancellationToken::new(),
            || Ok(Command::new("protocol-only-not-spawned")),
            |_, candidate| {
                assert_eq!(candidate, ResolvedVideoEncoder::NvidiaNvenc);
                Err(mondrian_core::MondrianError::Other(anyhow::anyhow!(
                    "unsupported driver"
                )))
            },
        )
        .expect("ordinary codec fallback remains legal");
        assert_eq!(selected.encoder, ResolvedVideoEncoder::Libx264);
        assert_eq!(
            selected.diagnostics.hardware_admission,
            ExportHardwareEncoderAdmission::ProbeFailed
        );
        assert_eq!(
            selected.diagnostics.hardware_candidate,
            Some(ExportVideoEncoderImplementation::NvidiaNvenc)
        );
        assert_eq!(
            selected.diagnostics.selected_encoder,
            ExportVideoEncoderImplementation::Libx264
        );
        assert_eq!(
            selected.diagnostics.frame_transport,
            ExportVideoEncoderFrameTransport::CpuRawvideoPipe
        );
    }

    #[test]
    fn successful_hardware_probe_retains_adapter_selection_and_cpu_transport() {
        let selected = resolve_video_encoder_with_probe(
            &h264(),
            Some(&test_adapter()),
            false,
            &ExecutionCancellationToken::new(),
            || Ok(Command::new("protocol-only-not-spawned")),
            |_, candidate| {
                assert_eq!(candidate, ResolvedVideoEncoder::NvidiaNvenc);
                Ok(())
            },
        )
        .expect("successful probe");
        assert_eq!(selected.encoder, ResolvedVideoEncoder::NvidiaNvenc);
        assert_eq!(
            selected.diagnostics,
            ExportVideoEncoderDiagnostics {
                selected_encoder: ExportVideoEncoderImplementation::NvidiaNvenc,
                hardware_selected: true,
                frame_transport: ExportVideoEncoderFrameTransport::CpuRawvideoPipe,
                hardware_admission: ExportHardwareEncoderAdmission::ProbePassed,
                hardware_candidate: Some(ExportVideoEncoderImplementation::NvidiaNvenc),
                renderer_adapter_vendor: Some(NVIDIA_VENDOR_ID),
                renderer_adapter_device: Some(0),
                renderer_adapter_backend: Some(ExportVideoEncoderRendererBackend::Other),
            }
        );
    }

    #[test]
    fn cancellation_during_probe_cannot_select_an_encoder() {
        for successful_probe in [false, true] {
            let cancellation = ExecutionCancellationToken::new();
            let result = resolve_video_encoder_with_probe(
                &h264(),
                Some(&test_adapter()),
                false,
                &cancellation,
                || Ok(Command::new("protocol-only-not-spawned")),
                |_, _| {
                    cancellation.cancel();
                    if successful_probe {
                        Ok(())
                    } else {
                        Err(mondrian_core::MondrianError::Cancelled)
                    }
                },
            );
            assert!(matches!(
                result,
                Err(mondrian_core::MondrianError::Cancelled)
            ));
        }
    }

    #[test]
    fn unclosed_probe_worker_cannot_select_software_fallback() {
        let result = resolve_video_encoder_with_probe(
            &h264(),
            Some(&test_adapter()),
            false,
            &ExecutionCancellationToken::new(),
            || Ok(Command::new("protocol-only-not-spawned")),
            |_, _| {
                Err(mondrian_core::MondrianError::Other(anyhow::Error::new(
                    mondrian_media::SupervisedProcessError::WorkerClosure {
                        stage: mondrian_media::SupervisedProcessStage::StdoutDrain,
                        detail: "worker remains active".to_owned(),
                    },
                )))
            },
        );
        let error = result.expect_err("unclosed process resources are not codec unavailability");
        let mondrian_core::MondrianError::Other(source) = error else {
            panic!("retain the structured process failure");
        };
        assert!(source.is::<mondrian_media::SupervisedProcessError>());
    }

    #[test]
    fn canceled_admission_never_selects_a_software_shortcut() {
        let cancellation = ExecutionCancellationToken::new();
        cancellation.cancel();
        for metadata in [false, true] {
            let result = resolve_video_encoder_with_probe(
                &h264(),
                None,
                metadata,
                &cancellation,
                || panic!("canceled admission must not create a command"),
                |_, _| panic!("canceled admission must not probe"),
            );
            assert!(matches!(
                result,
                Err(mondrian_core::MondrianError::Cancelled)
            ));
        }
    }

    #[test]
    fn candidates_are_qualified_by_active_adapter_vendor() {
        assert_eq!(
            hardware_candidate(&h264(), NVIDIA_VENDOR_ID),
            Some(ResolvedVideoEncoder::NvidiaNvenc)
        );
        assert_eq!(
            hardware_candidate(&h264(), INTEL_VENDOR_ID),
            Some(ResolvedVideoEncoder::IntelQsv)
        );
        assert_eq!(
            hardware_candidate(&h264(), AMD_VENDOR_ID),
            Some(ResolvedVideoEncoder::AmdAmf)
        );
        assert_eq!(hardware_candidate(&h264(), 0xffff), None);
    }

    #[test]
    fn hardware_args_do_not_claim_zero_copy_and_lower_backend_quality() {
        let mut command = Command::new("ffmpeg");
        apply_video_encoder_args(
            &mut command,
            &h264(),
            ResolvedVideoCodingStructure::H26xLongGop {
                keyframe_interval_frames: 60,
                max_b_frames: 3,
                closed_gop: true,
                scene_cut: crate::video_encoding::VideoSceneCutPolicy::Disabled,
            },
            ResolvedVideoEncoder::NvidiaNvenc,
        );
        let args = command
            .get_args()
            .map(|value| value.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(args.windows(2).any(|pair| pair == ["-c:v", "h264_nvenc"]));
        assert!(args.windows(2).any(|pair| pair == ["-cq", "18"]));
        assert!(args.windows(2).any(|pair| pair == ["-g", "60"]));
    }

    #[test]
    #[ignore = "manual real adapter/driver/FFmpeg hardware encoder qualification"]
    fn active_renderer_adapter_completes_hardware_encoder_probe() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("GPU probe runtime");
        let context = runtime
            .block_on(mondrian_renderer::GpuContext::new())
            .expect("active renderer adapter");
        let adapter = ActiveGraphicsAdapterIdentity::from(&context.adapter.get_info());
        let expected = hardware_candidate(&h264(), adapter.vendor);
        let mut preset = crate::preset::ExportPreset::h264_aac_sdr_1080p();
        preset.resolution = Some(crate::preset::Resolution { width: 256, height: 256 });
        preset.frame_rate =
            crate::preset::ExportParameter::Explicit(mondrian_core::Rational::FPS_30);
        let delivery = crate::delivery::resolve_export_delivery(
            &preset,
            &mondrian_timeline::sequence::SequenceSettings::default(),
            &mondrian_core::ProjectColorEnvironment::default(),
        )
        .unwrap();
        let selected = resolve_video_encoder(
            &delivery,
            Some(&adapter),
            false,
            &ExecutionCancellationToken::new(),
        )
        .expect("bounded encoder resolution");
        eprintln!("adapter={adapter:?} expected={expected:?} selected={selected:?}");
        if let Some(expected) = expected {
            assert_eq!(
                selected.encoder, expected,
                "known GPU vendor must pass its real encoder probe"
            );
        } else {
            assert_eq!(selected.encoder, ResolvedVideoEncoder::Libx264);
        }
    }
}
