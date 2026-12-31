//! Exact physical source and geometry contracts for Preview decode.
//!
//! These values deliberately exclude Asset identity, authoring interpretation,
//! scheduling priority, generation, and presentation demand. They describe only
//! the physical file/stream revision, exact source-local target, media color
//! conversion input, and the geometry/payload contract that the media Adapter
//! is allowed to execute.

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use mondrian_core::{
    CameraRawAdapter, CameraRawInterpretation, ColorSpace, Resolution, SourceSampleTarget,
    SourceSamplingBoundary, TimelineTime,
};
use serde::{Deserialize, Serialize};

use super::{MediaFileFingerprint, PreviewHardwareDecodeRequest, PreviewSourceColorContract};
use crate::info::{PixelFormat, VideoCodec, VideoCodecProfile, VideoStreamInfo};
use crate::proxy::{
    ProxyArtifactManifest, ProxyEncodingProfile, PROXY_MANIFEST_VERSION,
    PROXY_PRIMARY_VIDEO_STREAM_INDEX,
};

/// Versioned Camera RAW development identity shared by Preview and Export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CameraRawDecodeIntent {
    /// Source Adapter proven by the media probe.
    adapter: CameraRawAdapter,
    /// Persistent author controls.
    interpretation: CameraRawInterpretation,
    /// Exact algorithm revision included in every decode/cache identity.
    algorithm_version: u16,
}

impl CameraRawDecodeIntent {
    /// Current deterministic DNG development algorithm revision.
    pub const ALGORITHM_VERSION: u16 = 1;

    /// Build and validate an executable RAW development identity.
    pub fn new(
        adapter: CameraRawAdapter,
        interpretation: CameraRawInterpretation,
    ) -> Result<Self, PreviewDecodeContractError> {
        interpretation.validate().map_err(|error| {
            PreviewDecodeContractError::InvalidCameraRawInterpretation { reason: error.to_string() }
        })?;
        Ok(Self {
            adapter,
            interpretation,
            algorithm_version: Self::ALGORITHM_VERSION,
        })
    }

    /// Source Adapter proven by the media probe.
    pub const fn adapter(self) -> CameraRawAdapter {
        self.adapter
    }

    /// Persistent author controls carried by this exact execution identity.
    pub const fn interpretation(self) -> CameraRawInterpretation {
        self.interpretation
    }

    /// Exact development algorithm revision.
    pub const fn algorithm_version(self) -> u16 {
        self.algorithm_version
    }

    fn validate_current(self) -> Result<(), PreviewDecodeContractError> {
        self.interpretation.validate().map_err(|error| {
            PreviewDecodeContractError::InvalidCameraRawInterpretation { reason: error.to_string() }
        })?;
        if self.algorithm_version != Self::ALGORITHM_VERSION {
            return Err(
                PreviewDecodeContractError::UnsupportedCameraRawAlgorithmVersion {
                    algorithm_version: self.algorithm_version,
                },
            );
        }
        Ok(())
    }
}

/// Decoder-native surface family conservatively inferred from physical source evidence.
///
/// This is an admission hint, not proof that a decoder or renderer produced or
/// imported such a surface. Actual decoded frames retain their independent
/// [`crate::DecodedVideoSurfaceFormat`] evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreviewNativeSurfaceHint {
    /// An opaque 8-bit 4:2:0 source may decode to an NV12 hardware surface.
    Nv12,
    /// An opaque 10-bit 4:2:0 source may decode to a P010 hardware surface.
    P010,
    /// A 12-bit 4:2:0 source may decode to a P012-family hardware surface.
    Yuv420p12,
    /// A 16-bit 4:2:0 source may decode to a P016-family hardware surface.
    Yuv420p16,
    /// A 10-bit 4:2:2 source may decode to a planar or packed platform surface.
    Yuv422p10,
    /// A 12-bit 4:2:2 source may decode to a planar or packed platform surface.
    Yuv422p12,
    /// A 16-bit 4:2:2 source may decode to a platform-native surface.
    Yuv422p16,
    /// A 10-bit 4:4:4 source may decode to a planar or packed platform surface.
    Yuv444p10,
    /// A 12-bit 4:4:4 source may decode to a planar or packed platform surface.
    Yuv444p12,
    /// A 16-bit 4:4:4 source may decode to a platform-native surface.
    Yuv444p16,
    /// A ProRes 4444 straight-alpha source may decode to a native YUVA surface.
    Yuva444p12,
}

/// Compact CPU YUV representation conservatively inferred from a probed source.
///
/// This is planning evidence only. The decoded frame remains authoritative and
/// may still fall back to another CPU representation when FFmpeg produces a
/// different surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreviewCompactCpuYuvHint {
    /// Eight-bit 4:2:0 with interleaved CbCr samples.
    Nv12,
    /// Ten-bit 4:2:0 with interleaved CbCr and left-aligned component words.
    P010,
    /// Planar eight-bit 4:2:0 retained as immutable Y, Cb, and Cr planes.
    Yuv420p,
    /// Planar little-endian ten-bit 4:2:0 with right-aligned component samples.
    Yuv420p10le,
    /// Planar little-endian twelve-bit YUV 4:2:0 with right-aligned samples.
    Yuv420p12le,
    /// Planar little-endian sixteen-bit YUV 4:2:0.
    Yuv420p16le,
    /// Planar little-endian 10-bit 4:2:2 retained as immutable Y, Cb, and Cr planes.
    Yuv422p10le,
    /// Planar little-endian twelve-bit YUV 4:2:2 with right-aligned samples.
    Yuv422p12le,
    /// Planar little-endian sixteen-bit YUV 4:2:2.
    Yuv422p16le,
    /// Planar eight-bit 4:2:2 with full-height chroma planes.
    Yuv422p,
    /// Planar eight-bit 4:4:4 with full-resolution chroma planes.
    Yuv444p,
    /// Planar little-endian ten-bit 4:4:4 with right-aligned samples.
    Yuv444p10le,
    /// Planar little-endian twelve-bit YUV 4:4:4 with right-aligned samples.
    Yuv444p12le,
    /// Planar little-endian sixteen-bit YUV 4:4:4.
    Yuv444p16le,
    /// Planar twelve-bit 4:4:4 color and full-resolution straight alpha.
    Yuva444p12le,
}

impl PreviewCompactCpuYuvHint {
    /// Resolve the single Media-owned compact CPU plane admission from a probed format.
    pub const fn from_pixel_format(pixel_format: PixelFormat) -> Option<PreviewCompactCpuYuvHint> {
        match pixel_format {
            PixelFormat::Nv12 => Some(PreviewCompactCpuYuvHint::Nv12),
            PixelFormat::P010 => Some(PreviewCompactCpuYuvHint::P010),
            PixelFormat::Yuv420p => Some(PreviewCompactCpuYuvHint::Yuv420p),
            PixelFormat::Yuv420p10le => Some(PreviewCompactCpuYuvHint::Yuv420p10le),
            PixelFormat::Yuv420p12le => Some(PreviewCompactCpuYuvHint::Yuv420p12le),
            PixelFormat::Yuv420p16le => Some(PreviewCompactCpuYuvHint::Yuv420p16le),
            PixelFormat::Yuv422p => Some(PreviewCompactCpuYuvHint::Yuv422p),
            PixelFormat::Yuv444p => Some(PreviewCompactCpuYuvHint::Yuv444p),
            PixelFormat::Yuv444p10le => Some(PreviewCompactCpuYuvHint::Yuv444p10le),
            PixelFormat::Yuv444p12le => Some(PreviewCompactCpuYuvHint::Yuv444p12le),
            PixelFormat::Yuv444p16le => Some(PreviewCompactCpuYuvHint::Yuv444p16le),
            PixelFormat::Yuva444p12le => Some(PreviewCompactCpuYuvHint::Yuva444p12le),
            PixelFormat::Yuv422p10le => Some(PreviewCompactCpuYuvHint::Yuv422p10le),
            PixelFormat::Yuv422p12le => Some(PreviewCompactCpuYuvHint::Yuv422p12le),
            PixelFormat::Yuv422p16le => Some(PreviewCompactCpuYuvHint::Yuv422p16le),
            _ => None,
        }
    }

    /// Upper bound on tightly packed bytes per luma pixel for even extents.
    ///
    /// Fractional ratios round up. Use `retained_bytes_for_extent` for physical
    /// admission, including odd chroma extents and aligned row strides.
    pub const fn retained_bytes_per_pixel(self) -> usize {
        match self {
            Self::Yuv420p | Self::Nv12 | Self::Yuv422p => 2,
            Self::Yuv420p10le
            | Self::Yuv420p12le
            | Self::Yuv420p16le
            | Self::P010
            | Self::Yuv444p => 3,
            Self::Yuv422p10le | Self::Yuv422p12le | Self::Yuv422p16le => 4,
            Self::Yuv444p10le | Self::Yuv444p12le | Self::Yuv444p16le => 6,
            Self::Yuva444p12le => 8,
        }
    }

    /// Conservative retained FFmpeg plane bytes for one materialized extent.
    ///
    /// Software decoders may align each plane row beyond the visible raster.
    /// Reserving 256-byte row alignment keeps admission valid across SIMD and
    /// codec-specific allocation policies while avoiding a full-frame copy
    /// merely to make the allocation tightly packed.
    pub const fn retained_bytes_for_extent(self, extent: Resolution) -> usize {
        match self {
            Self::Yuva444p12le => {
                align_up_saturating((extent.width as usize).saturating_mul(2), 256)
                    .saturating_mul(4)
                    .saturating_mul(extent.height as usize)
            }
            Self::Yuv420p
            | Self::Yuv420p10le
            | Self::Yuv420p12le
            | Self::Yuv420p16le
            | Self::Nv12
            | Self::P010 => {
                let component_bytes = match self {
                    Self::Yuv420p | Self::Nv12 => 1,
                    _ => 2,
                };
                let luma_row = align_up_saturating(
                    (extent.width as usize).saturating_mul(component_bytes),
                    256,
                );
                let chroma_row = align_up_saturating(
                    (extent.width.div_ceil(2) as usize).saturating_mul(component_bytes),
                    256,
                );
                luma_row.saturating_mul(extent.height as usize).saturating_add(
                    chroma_row.saturating_mul(2).saturating_mul(extent.height.div_ceil(2) as usize),
                )
            }
            Self::Yuv422p
            | Self::Yuv422p10le
            | Self::Yuv422p12le
            | Self::Yuv422p16le
            | Self::Yuv444p
            | Self::Yuv444p10le
            | Self::Yuv444p12le
            | Self::Yuv444p16le => {
                let component_bytes = match self {
                    Self::Yuv422p | Self::Yuv444p => 1,
                    _ => 2,
                };
                let chroma_width = match self {
                    Self::Yuv444p | Self::Yuv444p10le | Self::Yuv444p12le | Self::Yuv444p16le => {
                        extent.width
                    }
                    _ => extent.width.div_ceil(2),
                };
                let luma_row = align_up_saturating(
                    (extent.width as usize).saturating_mul(component_bytes),
                    256,
                );
                let chroma_row = align_up_saturating(
                    (chroma_width as usize).saturating_mul(component_bytes),
                    256,
                );
                luma_row
                    .saturating_add(chroma_row.saturating_mul(2))
                    .saturating_mul(extent.height as usize)
            }
        }
    }
}

const fn align_up_saturating(value: usize, alignment: usize) -> usize {
    if alignment == 0 {
        return value;
    }
    let units = value.saturating_add(alignment.saturating_sub(1)) / alignment;
    units.saturating_mul(alignment)
}

/// Strength of physical Alpha evidence attached to one decode source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreviewDecodeAlphaPresence {
    /// Probe or generated-artifact evidence proves that the source is opaque.
    Opaque,
    /// Probe evidence proves that the source carries Alpha.
    Present,
    /// The caller has no complete sampling evidence; native output is forbidden.
    Unknown,
}

/// Convert a logical picture demand into the target of a physical decoder.
/// Only explicit evidence of one original still authorizes indefinite holds.
/// Timed sources, generated video proxies and unknown sources retain their
/// requested coordinate and boundary, including strict reverse ownership.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PictureDecodeTiming {
    /// No evidence that the physical stream is a still.
    Requested,
    /// One physical image occupies arbitrary logical presentation times.
    Still,
}

impl PictureDecodeTiming {
    /// Lower before constructing a decode cache key. Never retime a Clip,
    /// an Effect evaluation, a temporal request or its placement.
    pub const fn physical_sample(self, requested: SourceSampleTarget) -> SourceSampleTarget {
        match self {
            Self::Requested => requested,
            Self::Still => SourceSampleTarget::covering(TimelineTime::ZERO),
        }
    }
}

/// Exact selected absolute file path, revision, and physical video stream.
///
/// Construction requires a process-independent absolute path plus complete
/// filesystem object/change evidence. A path, length, or modification timestamp
/// alone can never become a reusable Preview decode identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PreviewDecodeSource {
    path: PathBuf,
    fingerprint: MediaFileFingerprint,
    video_stream_index: u32,
    alpha_presence: PreviewDecodeAlphaPresence,
    native_surface_hint: Option<PreviewNativeSurfaceHint>,
    compact_cpu_yuv_hint: Option<PreviewCompactCpuYuvHint>,
    cpu_component_bit_depth: Option<u8>,
    cpu_rgb_sampling: Option<bool>,
    timing: PictureDecodeTiming,
    source_extent: Resolution,
}

impl PreviewDecodeSource {
    /// Capture and validate one original media source from an admitted video-stream probe.
    pub fn capture_probed_stream(
        path: impl Into<PathBuf>,
        stream: &VideoStreamInfo,
    ) -> Result<Self, PreviewDecodeContractError> {
        let path = path.into();
        let fingerprint = MediaFileFingerprint::capture(&path);
        Self::from_probed_stream(path, fingerprint, stream)
    }

    /// Build one original media source from an already captured exact revision and probe.
    pub fn from_probed_stream(
        path: impl Into<PathBuf>,
        fingerprint: MediaFileFingerprint,
        stream: &VideoStreamInfo,
    ) -> Result<Self, PreviewDecodeContractError> {
        if stream.width == 0 || stream.height == 0 {
            return Err(PreviewDecodeContractError::EmptySourceExtent {
                stream_index: stream.index,
                width: stream.width,
                height: stream.height,
            });
        }
        let sampling =
            stream
                .proven_sampling()
                .ok_or(PreviewDecodeContractError::UnprovenSourceSampling {
                    stream_index: stream.index,
                })?;
        let alpha_presence = if sampling.has_alpha {
            PreviewDecodeAlphaPresence::Present
        } else {
            PreviewDecodeAlphaPresence::Opaque
        };
        let mut source = Self::new(
            path.into(),
            fingerprint,
            stream.index,
            alpha_presence,
            native_surface_hint_from_stream(stream, sampling.pixel_format),
            PreviewCompactCpuYuvHint::from_pixel_format(sampling.pixel_format),
            Resolution { width: stream.width, height: stream.height },
        )?;
        source.cpu_component_bit_depth = Some(sampling.bit_depth);
        source.cpu_rgb_sampling = Some(sampling.pixel_format.is_rgb());
        Ok(source)
    }

    /// Capture and validate one generated proxy artifact under its exact manifest contract.
    ///
    /// Mondrian proxy publication maps the first selected picture to output
    /// stream zero. Its native surface hint comes from the artifact encoding
    /// profile, never from the original source probe.
    pub fn capture_proxy_artifact(
        path: impl Into<PathBuf>,
        manifest: &ProxyArtifactManifest,
        source_extent: Resolution,
    ) -> Result<Self, PreviewDecodeContractError> {
        let path = path.into();
        let fingerprint = MediaFileFingerprint::capture(&path);
        Self::from_proxy_artifact(path, fingerprint, manifest, source_extent)
    }

    /// Build one generated proxy source from an already captured exact revision.
    pub fn from_proxy_artifact(
        path: impl Into<PathBuf>,
        fingerprint: MediaFileFingerprint,
        manifest: &ProxyArtifactManifest,
        source_extent: Resolution,
    ) -> Result<Self, PreviewDecodeContractError> {
        if manifest.version != PROXY_MANIFEST_VERSION {
            return Err(
                PreviewDecodeContractError::UnsupportedProxyManifestVersion {
                    actual: manifest.version,
                    expected: PROXY_MANIFEST_VERSION,
                },
            );
        }
        let native_surface_hint = match manifest.encoding {
            ProxyEncodingProfile::H264High8 => Some(PreviewNativeSurfaceHint::Nv12),
            ProxyEncodingProfile::H265Main10 => Some(PreviewNativeSurfaceHint::P010),
            ProxyEncodingProfile::DnxHrSq8 | ProxyEncodingProfile::DnxHrHqx10 => None,
        };
        let mut source = Self::new(
            path.into(),
            fingerprint,
            PROXY_PRIMARY_VIDEO_STREAM_INDEX,
            PreviewDecodeAlphaPresence::Opaque,
            native_surface_hint,
            match manifest.encoding {
                ProxyEncodingProfile::DnxHrHqx10 => Some(PreviewCompactCpuYuvHint::Yuv422p10le),
                ProxyEncodingProfile::H264High8 => Some(PreviewCompactCpuYuvHint::Yuv420p),
                ProxyEncodingProfile::H265Main10 => Some(PreviewCompactCpuYuvHint::Yuv420p10le),
                ProxyEncodingProfile::DnxHrSq8 => None,
            },
            source_extent,
        )?;
        source.cpu_component_bit_depth = Some(match manifest.encoding {
            ProxyEncodingProfile::H264High8 | ProxyEncodingProfile::DnxHrSq8 => 8,
            ProxyEncodingProfile::H265Main10 | ProxyEncodingProfile::DnxHrHqx10 => 10,
        });
        source.cpu_rgb_sampling = Some(false);
        Ok(source)
    }

    /// Build an exact CPU-only source when no complete sampling evidence was frozen.
    ///
    /// This constructor is intended for callers such as immutable Export
    /// snapshots that already froze path/revision/stream but deliberately do
    /// not claim native-surface eligibility. `source_extent` is the frozen
    /// stream's own raster extent, never a consumer/output extent.
    pub fn from_frozen_cpu_stream(
        path: impl Into<PathBuf>,
        fingerprint: MediaFileFingerprint,
        video_stream_index: u32,
        source_extent: Resolution,
    ) -> Result<Self, PreviewDecodeContractError> {
        Self::new(
            path.into(),
            fingerprint,
            video_stream_index,
            PreviewDecodeAlphaPresence::Unknown,
            None,
            None,
            source_extent,
        )
    }

    fn new(
        path: PathBuf,
        fingerprint: MediaFileFingerprint,
        video_stream_index: u32,
        alpha_presence: PreviewDecodeAlphaPresence,
        native_surface_hint: Option<PreviewNativeSurfaceHint>,
        compact_cpu_yuv_hint: Option<PreviewCompactCpuYuvHint>,
        source_extent: Resolution,
    ) -> Result<Self, PreviewDecodeContractError> {
        if path.as_os_str().is_empty() {
            return Err(PreviewDecodeContractError::EmptySourcePath);
        }
        if !path.is_absolute() {
            return Err(PreviewDecodeContractError::RelativeSourcePath {
                path: path.display().to_string(),
            });
        }
        if !fingerprint.authorizes_reuse() {
            return Err(PreviewDecodeContractError::IncompleteSourceRevision {
                path: path.display().to_string(),
            });
        }
        validate_extent(source_extent)?;
        Ok(Self {
            path,
            fingerprint,
            video_stream_index,
            alpha_presence,
            native_surface_hint,
            compact_cpu_yuv_hint,
            cpu_component_bit_depth: None,
            cpu_rgb_sampling: None,
            timing: PictureDecodeTiming::Requested,
            source_extent,
        })
    }

    /// Selected physical file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Complete file revision that must still match at execution.
    pub const fn fingerprint(&self) -> MediaFileFingerprint {
        self.fingerprint
    }

    /// Absolute physical video stream selected from the container.
    pub const fn video_stream_index(&self) -> u32 {
        self.video_stream_index
    }

    /// Proven or explicitly unknown physical Alpha presence.
    pub const fn alpha_presence(&self) -> PreviewDecodeAlphaPresence {
        self.alpha_presence
    }

    /// Conservative native decoder surface family, when proven.
    pub const fn native_surface_hint(&self) -> Option<PreviewNativeSurfaceHint> {
        self.native_surface_hint
    }

    /// Compact CPU YUV layout expected from the selected physical stream.
    pub const fn compact_cpu_yuv_hint(&self) -> Option<PreviewCompactCpuYuvHint> {
        self.compact_cpu_yuv_hint
    }

    /// Freeze an admitted single-image Asset's physical source family.
    ///
    /// Callers must supply domain evidence; extensions and unknown CPU sources
    /// do not establish this fact. A still uses the bounded CPU-still Session
    /// slot and a single physical sample without changing presentation timing.
    pub fn with_still_image_source(mut self) -> Self {
        self.timing = PictureDecodeTiming::Still;
        self.native_surface_hint = None;
        self.compact_cpu_yuv_hint = None;
        self
    }

    /// Whether an admitted Asset established the single-image source family.
    pub const fn is_still_image(&self) -> bool {
        matches!(self.timing, PictureDecodeTiming::Still)
    }

    /// Select the sample of this physical file for a logical image demand.
    pub const fn physical_sample(&self, requested: SourceSampleTarget) -> SourceSampleTarget {
        self.timing.physical_sample(requested)
    }

    /// Conservative retained CPU RGBA source bytes per pixel, before working conversion.
    ///
    /// YCbCr retains unclamped encoded Float32 for CPU/Export parity. Integer
    /// RGB may also require Float32 when its range is resolved per picture.
    /// Explicit full-range RGB retains packed RGBA8/16. Unproven sources reserve
    /// float capacity. Compact
    /// YUV and native surfaces have separate representation-specific accounting.
    pub fn cpu_rgba_retained_bytes_per_pixel(&self, color: PreviewSourceColorContract) -> usize {
        if color.is_scene_linear()
            || self.cpu_rgb_sampling != Some(true)
            || (!color.is_data_texture()
                && !matches!(color.range, crate::DecodedVideoRangeContract::OverrideFull))
        {
            return 4 * std::mem::size_of::<f32>();
        }
        match self.cpu_component_bit_depth {
            None | Some(17..) => 4 * std::mem::size_of::<f32>(),
            Some(9..=16) => 4 * std::mem::size_of::<u16>(),
            Some(_) => 4,
        }
    }

    /// The source's own raster extent (never a consumer/output extent).
    pub const fn source_extent(&self) -> Resolution {
        self.source_extent
    }

    /// Whether this source has a supported native color and alpha contract.
    pub const fn permits_native_output(&self) -> bool {
        match self.alpha_presence {
            PreviewDecodeAlphaPresence::Opaque => self.native_surface_hint.is_some(),
            PreviewDecodeAlphaPresence::Present => {
                matches!(
                    self.native_surface_hint,
                    Some(PreviewNativeSurfaceHint::Yuva444p12)
                )
            }
            PreviewDecodeAlphaPresence::Unknown => false,
        }
    }
}

pub(super) const fn cpu_preview_uses_float(bit_depth: u8) -> bool {
    bit_depth > 8
}

/// Working representation quality requested by one Preview decode consumer.
///
/// This is a decode-policy input owned by the caller (Playback quality policy,
/// still-frame refinement, export). It selects the raster quality at which the
/// media's own representation is materialized; it is never a consumer/output
/// extent. `Full` keeps the source raster, while `Reduced { divisor }` bounds
/// the working raster to the source extent divided by `divisor` in both
/// dimensions (about 1/divisor^2 of the source pixels).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PreviewRepresentationQuality {
    /// Media's own representation at its source raster extent.
    #[default]
    Full,
    /// Reduced working raster at a bounded divisor of the source extent.
    Reduced { divisor: NonZeroU32 },
}

/// Media representation identity for Preview decode, fully decoupled from
/// every consumer/output resolution.
///
/// The representation is a decode-policy choice owned by the media layer.
/// Preview/sequence/export output dimensions are never part of this identity:
/// an output-extent change is a composition/spatial-target change and must not
/// invalidate the decoded-frame cache. A runtime recovery policy may instead
/// request an explicit `Reduced` representation, which intentionally rotates
/// the cache identity. The compositor and spatial stages own scaling from the
/// selected representation to the composition target, with the same contract
/// on GPU and on CPU fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreviewDecodeRepresentation {
    /// Media's own representation at its source raster extent, materialized as
    /// CPU-addressable pixels. Decode never swscales to an output extent.
    NativeCpu,
    /// Media's source raster retained as compact CPU YUV planes for direct
    /// Renderer upload and GPU color materialization.
    ///
    /// This identity is admitted only from an exact probed layout and a
    /// GPU-capable downstream payload contract. A decoder format mismatch is
    /// an execution error; it cannot silently expand into an RGBA payload
    /// under the same cache and residency identity.
    CompactCpuYuv,
    /// Reduced-raster compact CPU YUV planes for realtime recovery.
    ///
    /// The divisor is physical cache/materialization identity, while the
    /// underlying compressed-stream decoder remains reusable across Full,
    /// Half, and Quarter representation changes.
    ReducedCompactCpuYuv { divisor: NonZeroU32 },
    /// Media's own representation as a decoder-native surface at source
    /// extent; the renderer materializes the composition target from it.
    NativeSurface,
    /// A generated proxy artifact representation at the artifact's own raster
    /// extent. This is a decode-policy seam (the artifact itself), not an
    /// output-resolution alias.
    Proxy(Resolution),
    /// Reduced-raster decode at a bounded divisor of the source extent.
    ///
    /// The representation keeps the media's own quality contract — never a
    /// consumer/output extent — but decodes a smaller working raster when the
    /// realtime pipeline cannot afford the source-resolution representation.
    /// Both raster identities can be resident at the same time: a cache may
    /// hold the same clip at `Full` and `Reduced { divisor: 2 }` without one
    /// invalidating the other, exactly as it holds `NativeCpu` and
    /// `NativeSurface` for the same source today.
    Reduced { divisor: NonZeroU32 },
}

impl PreviewDecodeRepresentation {
    /// Resolve the only valid representation for one payload requirement,
    /// hardware intent, and representation quality.
    ///
    /// No output extent participates: the representation is derived from the
    /// source, hardware admission, and the requested working quality alone.
    pub fn canonical(
        source: &PreviewDecodeSource,
        payload_requirement: PreviewDecodePayloadRequirement,
        hardware_request: PreviewHardwareDecodeRequest,
        representation_quality: PreviewRepresentationQuality,
        source_color: PreviewSourceColorContract,
    ) -> Result<Self, PreviewDecodeContractError> {
        let native_requested = matches!(
            hardware_request,
            PreviewHardwareDecodeRequest::PreferGpuResident
                | PreviewHardwareDecodeRequest::RequireGpuResident
        );
        if payload_requirement == PreviewDecodePayloadRequirement::NativeAllowed
            && native_requested
            && source.permits_native_output()
            && !source_color.is_data_texture()
        {
            return Ok(Self::NativeSurface);
        }
        if hardware_request == PreviewHardwareDecodeRequest::RequireGpuResident {
            return Err(
                PreviewDecodeContractError::RequiredNativeOutputUnavailable {
                    alpha_presence: source.alpha_presence,
                    native_surface_hint: source.native_surface_hint,
                    payload_requirement,
                },
            );
        }
        match representation_quality {
            PreviewRepresentationQuality::Full
                if payload_requirement != PreviewDecodePayloadRequirement::CpuAddressable
                    && source.compact_cpu_yuv_hint().is_some()
                    && !source_color.is_scene_linear()
                    && !source_color.is_data_texture() =>
            {
                Ok(Self::CompactCpuYuv)
            }
            PreviewRepresentationQuality::Full => Ok(Self::NativeCpu),
            PreviewRepresentationQuality::Reduced { divisor } if divisor.get() == 1 => {
                Err(PreviewDecodeContractError::IdentityReducedRepresentation)
            }
            PreviewRepresentationQuality::Reduced { divisor }
                if payload_requirement != PreviewDecodePayloadRequirement::CpuAddressable
                    && source.compact_cpu_yuv_hint().is_some()
                    && !source_color.is_scene_linear()
                    && !source_color.is_data_texture() =>
            {
                Ok(Self::ReducedCompactCpuYuv { divisor })
            }
            PreviewRepresentationQuality::Reduced { divisor } => Ok(Self::Reduced { divisor }),
        }
    }

    /// Resolve the representation for a generated proxy artifact at its own
    /// raster extent. The artifact itself is the identity; no output extent.
    pub fn for_proxy_artifact(extent: Resolution) -> Result<Self, PreviewDecodeContractError> {
        validate_extent(extent)?;
        Ok(Self::Proxy(extent))
    }

    /// Whether this representation may be carried as a decoder-native surface.
    pub const fn is_native_surface(self) -> bool {
        matches!(self, Self::NativeSurface)
    }

    /// Whether this representation is CPU-addressable.
    pub const fn is_cpu_addressable(self) -> bool {
        !self.is_native_surface()
    }

    /// Whether this representation preserves exact compact CPU YUV planes.
    pub const fn is_compact_cpu_yuv(self) -> bool {
        matches!(
            self,
            Self::CompactCpuYuv | Self::ReducedCompactCpuYuv { .. }
        )
    }

    /// The representation's own raster extent given a concrete source extent.
    ///
    /// Native representations keep the source extent; a reduced representation
    /// scales the source raster by its divisor; a proxy representation keeps
    /// its artifact extent. This is the decode output extent — never an
    /// output/composition extent.
    pub const fn extent_for_source(self, source: Resolution) -> Resolution {
        match self {
            Self::NativeCpu | Self::CompactCpuYuv | Self::NativeSurface => source,
            Self::Reduced { divisor } | Self::ReducedCompactCpuYuv { divisor } => {
                let divisor = divisor.get();
                Resolution {
                    width: source.width.div_ceil(divisor),
                    height: source.height.div_ceil(divisor),
                }
            }
            Self::Proxy(extent) => extent,
        }
    }

    /// Legacy FFmpeg maximum dimensions for the representation given a source
    /// extent. Decode caps at the representation extent, never the consumer's
    /// output extent.
    pub fn maximum_dimensions_for_source(self, source: Resolution) -> (Option<u32>, Option<u32>) {
        let extent = self.extent_for_source(source);
        (Some(extent.width), Some(extent.height))
    }

    /// The representation's materialization extent for a concrete source
    /// raster, aspect-preserved within the representation extent.
    pub fn materialization_extent_for_source(self, source: Resolution) -> Resolution {
        self.extent_for_source(source)
    }
}

/// Addressability required by the downstream Preview execution path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreviewDecodePayloadRequirement {
    /// The downstream processor requires CPU RGB pixels rather than YUV planes.
    CpuAddressable,
    /// CPU decoding is required, but the downstream Renderer can consume compact
    /// YUV planes. Native GPU surfaces remain forbidden; unsupported plane
    /// layouts retain the ordinary CPU RGB representation.
    CpuYuvAllowed,
    /// A renderer-admitted native surface may be returned.
    NativeAllowed,
}

/// Exact cache/session-independent identity of one physical Preview decode.
///
/// The key contains no consumer/output extent: the representation is a
/// decode-policy identity, so an authored Viewer scale, Viewer size, or
/// sequence-output change never invalidates the decoded frame behind it.
/// Runtime recovery can still choose a different explicit representation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PreviewDecodeKey {
    source: PreviewDecodeSource,
    source_sample: SourceSampleTarget,
    representation: PreviewDecodeRepresentation,
    source_color: PreviewSourceColorContract,
    field_processing: super::PreviewSourceFieldProcessing,
    camera_raw: Option<CameraRawDecodeIntent>,
}

fn validate_source_sample(sample: SourceSampleTarget) -> Result<(), PreviewDecodeContractError> {
    if sample.time().is_negative() {
        return Err(PreviewDecodeContractError::NegativeSourceTime { source_time: sample.time() });
    }
    if sample.time().is_zero() && sample.boundary() == SourceSamplingBoundary::StrictPredecessor {
        return Err(PreviewDecodeContractError::SourceSampleBeforeOrigin {
            source_time: sample.time(),
            boundary: sample.boundary(),
        });
    }
    Ok(())
}

impl PreviewDecodeKey {
    /// Build a validated exact physical Preview decode key.
    pub fn new(
        source: PreviewDecodeSource,
        source_sample: SourceSampleTarget,
        representation: PreviewDecodeRepresentation,
        source_color: PreviewSourceColorContract,
    ) -> Result<Self, PreviewDecodeContractError> {
        let source_sample = source.physical_sample(source_sample);
        validate_source_sample(source_sample)?;
        validate_representation_for_source(representation, &source, source_color)?;
        Ok(Self {
            source,
            source_sample,
            representation,
            source_color,
            field_processing: super::PreviewSourceFieldProcessing::Automatic,
            camera_raw: None,
        })
    }

    /// Build a validated exact decode key for a probe-admitted camera RAW source.
    pub fn new_camera_raw(
        source: PreviewDecodeSource,
        source_sample: SourceSampleTarget,
        representation: PreviewDecodeRepresentation,
        source_color: PreviewSourceColorContract,
        camera_raw: CameraRawDecodeIntent,
    ) -> Result<Self, PreviewDecodeContractError> {
        camera_raw.validate_current()?;
        if representation.is_native_surface() || representation.is_compact_cpu_yuv() {
            return Err(PreviewDecodeContractError::CameraRawRequiresCpuFloat);
        }
        if source_color.color_space() != Some(ColorSpace::LinearRec709) {
            return Err(PreviewDecodeContractError::CameraRawRequiresLinearRec709 {
                actual: source_color.color_space(),
            });
        }
        let mut key = Self::new(source, source_sample, representation, source_color)?;
        key.camera_raw = Some(camera_raw);
        Ok(key)
    }

    /// Selected physical file and stream revision.
    pub const fn source(&self) -> &PreviewDecodeSource {
        &self.source
    }

    /// Exact media-source-local target.
    pub const fn source_sample(&self) -> SourceSampleTarget {
        self.source_sample
    }

    /// Retarget the same frozen physical source without reopening project state.
    /// Scan processing, RAW interpretation, representation and color remain
    /// exactly those admitted for the originating execution.
    pub fn at_source_sample(
        &self,
        source_sample: SourceSampleTarget,
    ) -> Result<Self, PreviewDecodeContractError> {
        // For timed images the strict predecessor of zero remains invalid.
        let source_sample = self.source.physical_sample(source_sample);
        validate_source_sample(source_sample)?;
        let mut next = self.clone();
        next.source_sample = source_sample;
        Ok(next)
    }

    /// Compare the complete decode contract except its exact sampling target.
    pub fn same_configuration(&self, other: &Self) -> bool {
        let mut retargeted = other.clone();
        retargeted.source_sample = self.source_sample;
        *self == retargeted
    }

    /// Decode-policy representation identity (no output extent).
    pub const fn representation(&self) -> PreviewDecodeRepresentation {
        self.representation
    }

    /// App-resolved source color/range facts used by media conversion.
    pub const fn source_color(&self) -> PreviewSourceColorContract {
        self.source_color
    }

    /// Exact source scan/deinterlace identity.
    pub const fn field_processing(&self) -> super::PreviewSourceFieldProcessing {
        self.field_processing
    }

    /// Bind a resolved source scan/deinterlace identity into this key.
    ///
    /// A native-surface representation cannot currently satisfy software BWDIF;
    /// callers must choose a CPU-addressable representation or receive a stable
    /// contract error.
    pub fn with_field_processing(
        mut self,
        field_processing: super::PreviewSourceFieldProcessing,
    ) -> Result<Self, PreviewDecodeContractError> {
        if field_processing.requires_cpu_decode() && self.representation.is_native_surface() {
            return Err(PreviewDecodeContractError::DeinterlaceRequiresCpuAddressablePayload);
        }
        self.field_processing = field_processing;
        Ok(self)
    }

    /// Camera RAW development identity, when the probe admitted one.
    pub const fn camera_raw(&self) -> Option<CameraRawDecodeIntent> {
        self.camera_raw
    }
}

fn validate_representation_for_source(
    representation: PreviewDecodeRepresentation,
    source: &PreviewDecodeSource,
    source_color: PreviewSourceColorContract,
) -> Result<(), PreviewDecodeContractError> {
    match representation {
        PreviewDecodeRepresentation::NativeSurface => {
            if source_color.is_data_texture() {
                Err(PreviewDecodeContractError::DataTextureRequiresCpuRgb)
            } else if source.permits_native_output() {
                Ok(())
            } else {
                Err(PreviewDecodeContractError::NativeSourceUnavailable {
                    alpha_presence: source.alpha_presence,
                    native_surface_hint: source.native_surface_hint,
                })
            }
        }
        PreviewDecodeRepresentation::Reduced { divisor }
        | PreviewDecodeRepresentation::ReducedCompactCpuYuv { divisor }
            if divisor.get() == 1 =>
        {
            Err(PreviewDecodeContractError::IdentityReducedRepresentation)
        }
        PreviewDecodeRepresentation::CompactCpuYuv
        | PreviewDecodeRepresentation::ReducedCompactCpuYuv { .. } => {
            if source_color.is_data_texture() {
                Err(PreviewDecodeContractError::DataTextureRequiresCpuRgb)
            } else if source.compact_cpu_yuv_hint().is_some() && !source_color.is_scene_linear() {
                Ok(())
            } else {
                Err(PreviewDecodeContractError::CompactCpuYuvUnavailable {
                    compact_hint: source.compact_cpu_yuv_hint(),
                    source_color_space: source_color.color_space(),
                })
            }
        }
        PreviewDecodeRepresentation::Proxy(extent) => {
            if source_color.is_data_texture() {
                Err(PreviewDecodeContractError::DataTextureRequiresCpuRgb)
            } else {
                validate_extent(extent)
            }
        }
        PreviewDecodeRepresentation::NativeCpu | PreviewDecodeRepresentation::Reduced { .. } => {
            Ok(())
        }
    }
}

/// Invalid or incomplete physical Preview decode contract.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PreviewDecodeContractError {
    /// RAW author controls failed their closed bounds.
    #[error("invalid camera RAW interpretation: {reason}")]
    InvalidCameraRawInterpretation {
        /// Stable validation reason.
        reason: String,
    },
    /// Serialized or external state selected a development revision this build cannot execute.
    #[error("unsupported camera RAW algorithm version {algorithm_version}")]
    UnsupportedCameraRawAlgorithmVersion {
        /// Unrecognized development revision.
        algorithm_version: u16,
    },
    /// Camera RAW output is always CPU-addressable scene-linear float in this slice.
    #[error("camera RAW Preview decode requires CPU float output")]
    CameraRawRequiresCpuFloat,
    /// The only qualified deinterlacer is currently the CPU BWDIF Adapter.
    #[error("motion-adaptive deinterlace requires a CPU-addressable Preview payload")]
    DeinterlaceRequiresCpuAddressablePayload,
    /// Camera RAW Adapter output has one explicit source identity.
    #[error("camera RAW Preview decode requires LinearRec709 source identity, got {actual:?}")]
    CameraRawRequiresLinearRec709 {
        /// Contradictory input identity.
        actual: Option<ColorSpace>,
    },
    /// Empty paths cannot identify a physical source.
    #[error("Preview decode source path is empty")]
    EmptySourcePath,
    /// A reusable physical identity cannot depend on the process working directory.
    #[error("Preview decode source path is not absolute: {path}")]
    RelativeSourcePath {
        /// Relative path rejected by the contract.
        path: String,
    },
    /// The filesystem did not provide complete object/change evidence.
    #[error("Preview decode source revision is incomplete for {path}")]
    IncompleteSourceRevision {
        /// Source path whose revision was incomplete.
        path: String,
    },
    /// The probed stream had no non-empty physical raster.
    #[error("Preview video stream {stream_index} has an empty source extent {width}x{height}")]
    EmptySourceExtent {
        /// Absolute physical stream index.
        stream_index: u32,
        /// Invalid width.
        width: u32,
        /// Invalid height.
        height: u32,
    },
    /// Sampling fallbacks cannot authorize Alpha or native-surface behavior.
    #[error("Preview video stream {stream_index} has no proven sampling contract")]
    UnprovenSourceSampling {
        /// Absolute physical stream index.
        stream_index: u32,
    },
    /// Only the current generated-proxy manifest contract is executable.
    #[error("Preview proxy manifest version {actual} is unsupported; expected {expected}")]
    UnsupportedProxyManifestVersion {
        /// Observed manifest version.
        actual: u16,
        /// Current executable manifest version.
        expected: u16,
    },
    /// CPU geometry must be non-empty.
    #[error("Preview decode geometry is empty: {width}x{height}")]
    EmptyDecodeExtent {
        /// Invalid width.
        width: u32,
        /// Invalid height.
        height: u32,
    },
    /// Divisor one duplicates the canonical full CPU representation.
    #[error("Preview reduced representation divisor must be greater than one")]
    IdentityReducedRepresentation,
    /// Native geometry requires an opaque source with a supported surface hint.
    #[error(
        "source-native Preview geometry is unavailable for alpha={alpha_presence:?}, surface={native_surface_hint:?}"
    )]
    NativeSourceUnavailable {
        /// Physical Alpha evidence.
        alpha_presence: PreviewDecodeAlphaPresence,
        /// Physical native-surface hint.
        native_surface_hint: Option<PreviewNativeSurfaceHint>,
    },
    /// Compact CPU YUV requires an exact physical layout and nonlinear source encoding.
    #[error(
        "compact CPU YUV Preview output is unavailable for hint={compact_hint:?}, color={source_color_space:?}"
    )]
    CompactCpuYuvUnavailable {
        /// Exact physical compact-layout evidence, when present.
        compact_hint: Option<PreviewCompactCpuYuvHint>,
        /// Resolved source color identity.
        source_color_space: Option<mondrian_core::ColorSpace>,
    },
    /// Data textures require CPU-addressable RGB samples so no YCbCr or native
    /// color conversion can silently alter their numeric channels.
    #[error("data-texture Preview decode requires CPU-addressable RGB output")]
    DataTextureRequiresCpuRgb,
    /// A required native request cannot be reconciled with source/output facts.
    #[error(
        "required native Preview output is unavailable for requirement={payload_requirement:?}, alpha={alpha_presence:?}, surface={native_surface_hint:?}"
    )]
    RequiredNativeOutputUnavailable {
        /// Physical Alpha evidence.
        alpha_presence: PreviewDecodeAlphaPresence,
        /// Physical native-surface hint.
        native_surface_hint: Option<PreviewNativeSurfaceHint>,
        /// Downstream payload requirement.
        payload_requirement: PreviewDecodePayloadRequirement,
    },
    /// Physical decode targets are nonnegative.
    #[error("Preview source target is negative: {source_time}")]
    NegativeSourceTime {
        /// Invalid source-local target.
        source_time: TimelineTime,
    },
    /// A strict-predecessor request at source origin has no physical sample.
    #[error("Preview source sample precedes origin: time={source_time}, boundary={boundary:?}")]
    SourceSampleBeforeOrigin {
        /// Exact source-local boundary.
        source_time: TimelineTime,
        /// Sampling boundary that selected the missing predecessor.
        boundary: SourceSamplingBoundary,
    },
}

fn validate_extent(extent: Resolution) -> Result<(), PreviewDecodeContractError> {
    if extent.width == 0 || extent.height == 0 {
        return Err(PreviewDecodeContractError::EmptyDecodeExtent {
            width: extent.width,
            height: extent.height,
        });
    }
    Ok(())
}

const fn native_surface_hint_from_pixel_format(
    pixel_format: PixelFormat,
) -> Option<PreviewNativeSurfaceHint> {
    match pixel_format {
        PixelFormat::Yuv420p | PixelFormat::Nv12 => Some(PreviewNativeSurfaceHint::Nv12),
        PixelFormat::Yuv420p10le | PixelFormat::P010 => Some(PreviewNativeSurfaceHint::P010),
        PixelFormat::Yuv420p12le | PixelFormat::P012 => Some(PreviewNativeSurfaceHint::Yuv420p12),
        PixelFormat::Yuv420p16le | PixelFormat::P016 => Some(PreviewNativeSurfaceHint::Yuv420p16),
        PixelFormat::Yuv422p10le => Some(PreviewNativeSurfaceHint::Yuv422p10),
        PixelFormat::Yuv422p12le => Some(PreviewNativeSurfaceHint::Yuv422p12),
        PixelFormat::Yuv422p16le => Some(PreviewNativeSurfaceHint::Yuv422p16),
        PixelFormat::Yuv444p10le => Some(PreviewNativeSurfaceHint::Yuv444p10),
        PixelFormat::Yuv444p12le => Some(PreviewNativeSurfaceHint::Yuv444p12),
        PixelFormat::Yuv444p16le => Some(PreviewNativeSurfaceHint::Yuv444p16),
        PixelFormat::Yuva444p12le => Some(PreviewNativeSurfaceHint::Yuva444p12),
        PixelFormat::Yuv422p
        | PixelFormat::Yuv411p
        | PixelFormat::Yuv444p
        | PixelFormat::Gbrp10le
        | PixelFormat::Gbrp12le
        | PixelFormat::Gbrp16le
        | PixelFormat::Gbrap10le
        | PixelFormat::Gbrap12le
        | PixelFormat::Gbrap16le
        | PixelFormat::Gbrpf16le
        | PixelFormat::Gbrpf16be
        | PixelFormat::Gbrapf16le
        | PixelFormat::Gbrapf16be
        | PixelFormat::Gbrpf32le
        | PixelFormat::Gbrpf32be
        | PixelFormat::Gbrapf32le
        | PixelFormat::Gbrapf32be
        | PixelFormat::Rgb24
        | PixelFormat::Bgr24
        | PixelFormat::Rgba
        | PixelFormat::Bgra
        | PixelFormat::Argb
        | PixelFormat::Abgr
        | PixelFormat::Rgba64le
        | PixelFormat::BayerRggb8
        | PixelFormat::BayerBggr8
        | PixelFormat::BayerGbrg8
        | PixelFormat::BayerGrbg8
        | PixelFormat::BayerRggb16le
        | PixelFormat::BayerBggr16le
        | PixelFormat::BayerGbrg16le
        | PixelFormat::BayerGrbg16le => None,
    }
}

fn native_surface_hint_from_stream(
    stream: &VideoStreamInfo,
    pixel_format: PixelFormat,
) -> Option<PreviewNativeSurfaceHint> {
    let surface = native_surface_hint_from_pixel_format(pixel_format)?;
    // The direct macOS adapter needs an encoded color contract it can
    // represent. Missing source tags remain valid for shared CPU sampling and
    // App-owned interpretation; they cannot authorize a strict native request.
    #[cfg(target_os = "macos")]
    if matches!(stream.codec, VideoCodec::ProRes(_) | VideoCodec::H265)
        && !stream.color_metadata.as_ref().is_some_and(|metadata| {
            metadata.primaries.specified
                && metadata.transfer.specified
                && metadata.matrix.specified
                && super::videotoolbox::supports_source_color_contract(
                    metadata.primaries.code,
                    metadata.transfer.code,
                    metadata.matrix.code,
                    stream.color_range,
                )
        })
    {
        return None;
    }
    match surface {
        PreviewNativeSurfaceHint::Yuva444p12 => matches!(
            stream.codec,
            VideoCodec::ProRes(
                mondrian_core::ProResVariant::R4444 | mondrian_core::ProResVariant::R4444Xq
            )
        )
        .then_some(surface),
        PreviewNativeSurfaceHint::Nv12 => match &stream.codec {
            VideoCodec::H264 => (!matches!(
                stream.codec_profile,
                VideoCodecProfile::H264High10
                    | VideoCodecProfile::H264High10Intra
                    | VideoCodecProfile::H264High422
                    | VideoCodecProfile::H264High422Intra
                    | VideoCodecProfile::H264High444
                    | VideoCodecProfile::H264High444Predictive
                    | VideoCodecProfile::H264High444Intra
                    | VideoCodecProfile::H264Cavlc444
            ))
            .then_some(surface),
            VideoCodec::H265 | VideoCodec::Av1 | VideoCodec::Vp9 => Some(surface),
            _ => None,
        },
        PreviewNativeSurfaceHint::P010 => match &stream.codec {
            VideoCodec::H265
                if matches!(
                    stream.codec_profile,
                    VideoCodecProfile::HevcMain10
                        | VideoCodecProfile::HevcRangeExtensions
                        | VideoCodecProfile::Unknown
                ) =>
            {
                Some(surface)
            }
            VideoCodec::Av1 | VideoCodec::Vp9 => Some(surface),
            _ => None,
        },
        PreviewNativeSurfaceHint::Yuv420p12
        | PreviewNativeSurfaceHint::Yuv420p16
        | PreviewNativeSurfaceHint::Yuv422p10
        | PreviewNativeSurfaceHint::Yuv422p12
        | PreviewNativeSurfaceHint::Yuv422p16
        | PreviewNativeSurfaceHint::Yuv444p10
        | PreviewNativeSurfaceHint::Yuv444p12
        | PreviewNativeSurfaceHint::Yuv444p16 => match &stream.codec {
            VideoCodec::H265
                if matches!(
                    stream.codec_profile,
                    VideoCodecProfile::HevcRangeExtensions | VideoCodecProfile::Unknown
                ) =>
            {
                Some(surface)
            }
            // Probe describes software reconstruction precision. The native
            // adapter separately validates the actual CVPixelBuffer format.
            VideoCodec::ProRes(
                mondrian_core::ProResVariant::Proxy
                | mondrian_core::ProResVariant::Lt
                | mondrian_core::ProResVariant::Standard
                | mondrian_core::ProResVariant::Hq,
            ) if matches!(
                surface,
                PreviewNativeSurfaceHint::Yuv422p10 | PreviewNativeSurfaceHint::Yuv422p12
            ) =>
            {
                Some(surface)
            }
            VideoCodec::Av1 | VideoCodec::Vp9 => Some(surface),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use mondrian_core::{
        ColorSpace, DetectedColorInterpretation, MediaFileChangeStamp, MediaFileObjectIdentity,
        Rational, VideoCodec, VideoCodecProfile,
    };

    use super::*;
    use crate::proxy::{
        ProxyArtifactSettings, ProxyColorContract, ProxyResolution, ProxySourceFingerprint,
    };
    use crate::DecodedVideoRange;

    fn exact_fingerprint(seed: u64) -> MediaFileFingerprint {
        MediaFileFingerprint {
            len: Some(seed.saturating_add(1)),
            modified_secs: Some(seed.saturating_add(2)),
            modified_nanos: Some((seed % u64::from(u32::MAX)) as u32),
            object_identity: Some(MediaFileObjectIdentity::Unix {
                device: seed.saturating_add(3),
                inode: seed.saturating_add(4),
            }),
            change_stamp: Some(MediaFileChangeStamp::Unix {
                seconds: seed as i64,
                nanoseconds: seed.saturating_add(5) as i64,
            }),
        }
    }

    fn absolute_test_path(label: impl AsRef<std::path::Path>) -> PathBuf {
        std::env::temp_dir().join("mondrian-preview-decode-contract").join(label)
    }

    fn video_stream(
        index: u32,
        pixel_format: PixelFormat,
        pixel_format_proven: bool,
    ) -> VideoStreamInfo {
        VideoStreamInfo {
            index,
            codec: VideoCodec::H265,
            duration: Some(Duration::from_secs(1)),
            exact_duration: None,
            codec_profile: VideoCodecProfile::HevcMain10,
            width: 3840,
            height: 2160,
            picture: mondrian_core::PictureStreamMetadata::default(),
            frame_rate: Rational::new(25, 1),
            frame_rate_proven: true,
            source_timecode: None,
            production: Default::default(),
            pixel_format,
            pixel_format_proven,
            color_range: DecodedVideoRange::Limited,
            color_interpretation: DetectedColorInterpretation::decoder_unavailable(),
            color_metadata: Some(mondrian_core::VideoColorMetadata {
                primaries: mondrian_core::VideoColorTag {
                    code: 1,
                    name: Some("bt709".to_owned()),
                    specified: true,
                },
                transfer: mondrian_core::VideoColorTag {
                    code: 1,
                    name: Some("bt709".to_owned()),
                    specified: true,
                },
                matrix: mondrian_core::VideoColorTag {
                    code: 1,
                    name: Some("bt709".to_owned()),
                    specified: true,
                },
            }),
            color_metadata_hints: Vec::new(),
            hdr_metadata: Vec::new(),
            camera_raw: None,
            bit_depth: pixel_format.bit_depth(),
            has_alpha: pixel_format.has_alpha(),
            avg_bitrate: 1,
            total_frames: Some(25),
        }
    }

    fn proxy_manifest(encoding: ProxyEncodingProfile) -> ProxyArtifactManifest {
        ProxyArtifactManifest {
            version: PROXY_MANIFEST_VERSION,
            source: ProxySourceFingerprint {
                len: Some(1),
                modified_secs: Some(2),
                modified_nanos: Some(3),
                object_identity: Some(MediaFileObjectIdentity::Unix { device: 4, inode: 5 }),
                change_stamp: Some(MediaFileChangeStamp::Unix { seconds: 6, nanoseconds: 7 }),
            },
            color: ProxyColorContract::try_new(
                0,
                ColorSpace::Rec709,
                8,
                DecodedVideoRange::Limited,
                crate::DecodedVideoMatrix::Bt709,
            )
            .expect("valid proxy color"),
            settings: ProxyArtifactSettings { resolution: ProxyResolution::P720, crf: 20 },
            encoding,
        }
    }

    fn source_color() -> PreviewSourceColorContract {
        PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited)
    }

    #[test]
    fn retarget_preserves_frozen_file_stream_representation_color_and_scan_contract() {
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/original.mov"),
            exact_fingerprint(314),
            &video_stream(3, PixelFormat::Nv12, true),
        )
        .unwrap();
        let original = PreviewDecodeKey::new(
            source,
            SourceSampleTarget::covering(TimelineTime::new(7, 3).unwrap()),
            PreviewDecodeRepresentation::NativeCpu,
            source_color(),
        )
        .unwrap()
        .with_field_processing(
            super::super::PreviewSourceFieldProcessing::MotionAdaptiveFieldRate {
                dominance: mondrian_core::PictureFieldDominance::TopFirst,
            },
        )
        .unwrap();
        let sample = SourceSampleTarget::covering(TimelineTime::new(13, 24).unwrap());
        let next = original.at_source_sample(sample).unwrap();
        assert_eq!(next.source_sample(), sample);
        assert_eq!(
            original.source_sample().time(),
            TimelineTime::new(7, 3).unwrap()
        );
        assert!(original.same_configuration(&next));
        assert_eq!(next.source(), original.source());
        assert_eq!(next.field_processing(), original.field_processing());
        assert_eq!(next.source_color(), original.source_color());
        assert_eq!(next.representation(), original.representation());
        assert!(matches!(
            original.at_source_sample(SourceSampleTarget::covering(
                TimelineTime::new(-1, 24).unwrap()
            )),
            Err(PreviewDecodeContractError::NegativeSourceTime { .. })
        ));
        let before_origin = SourceSampleTarget::strict_predecessor(TimelineTime::ZERO);
        assert!(matches!(
            original.at_source_sample(before_origin),
            Err(PreviewDecodeContractError::SourceSampleBeforeOrigin { .. })
        ));
    }

    #[test]
    fn probed_source_preserves_absolute_stream_and_sampling_hint() {
        let stream = video_stream(7, PixelFormat::P010, true);
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/source.mov"),
            exact_fingerprint(10),
            &stream,
        )
        .expect("valid probed source");

        assert_eq!(source.video_stream_index(), 7);
        assert_eq!(
            source.native_surface_hint(),
            Some(PreviewNativeSurfaceHint::P010)
        );
        assert_eq!(source.alpha_presence(), PreviewDecodeAlphaPresence::Opaque);
    }

    #[test]
    fn native_surface_hint_rejects_codec_profile_false_positives() {
        let mut h264_high10 = video_stream(3, PixelFormat::Yuv420p10le, true);
        h264_high10.codec = VideoCodec::H264;
        h264_high10.codec_profile = VideoCodecProfile::H264High10;
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/h264-high10.mp4"),
            exact_fingerprint(14),
            &h264_high10,
        )
        .expect("H.264 High10 remains a valid CPU-decodable source");
        assert_eq!(source.native_surface_hint(), None);

        let mut hevc_main10 = video_stream(4, PixelFormat::Yuv420p10le, true);
        hevc_main10.codec = VideoCodec::H265;
        hevc_main10.codec_profile = VideoCodecProfile::HevcMain10;
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/hevc-main10.mp4"),
            exact_fingerprint(15),
            &hevc_main10,
        )
        .expect("HEVC Main10 remains eligible for P010 admission");
        assert_eq!(
            source.native_surface_hint(),
            Some(PreviewNativeSurfaceHint::P010)
        );

        let mut prores = video_stream(5, PixelFormat::Yuv420p, true);
        prores.codec = VideoCodec::ProRes(mondrian_core::ProResVariant::Proxy);
        prores.codec_profile = VideoCodecProfile::Unknown;
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/prores-proxy.mov"),
            exact_fingerprint(16),
            &prores,
        )
        .expect("ProRes remains a valid CPU-decodable source");
        assert_eq!(source.native_surface_hint(), None);
    }

    #[test]
    fn prores_422_native_hint_requires_matching_variant_and_reconstruction_surface() {
        use mondrian_core::ProResVariant;
        for variant in [
            ProResVariant::Proxy,
            ProResVariant::Lt,
            ProResVariant::Standard,
            ProResVariant::Hq,
            ProResVariant::R4444,
            ProResVariant::R4444Xq,
        ] {
            for pixel_format in [
                PixelFormat::Yuv422p10le,
                PixelFormat::Yuv422p12le,
                PixelFormat::Yuv422p16le,
                PixelFormat::Yuv420p10le,
                PixelFormat::Yuv444p12le,
            ] {
                let mut stream = video_stream(0, pixel_format, true);
                stream.codec = VideoCodec::ProRes(variant.clone());
                stream.codec_profile = VideoCodecProfile::Unknown;
                let source = PreviewDecodeSource::from_probed_stream(
                    absolute_test_path("media/prores.mov"),
                    exact_fingerprint(16),
                    &stream,
                )
                .expect("valid probed ProRes source");
                let eligible =
                    matches!(
                        pixel_format,
                        PixelFormat::Yuv422p10le | PixelFormat::Yuv422p12le
                    ) && !matches!(variant, ProResVariant::R4444 | ProResVariant::R4444Xq);
                let expected = match pixel_format {
                    PixelFormat::Yuv422p10le if eligible => {
                        Some(PreviewNativeSurfaceHint::Yuv422p10)
                    }
                    PixelFormat::Yuv422p12le if eligible => {
                        Some(PreviewNativeSurfaceHint::Yuv422p12)
                    }
                    _ => None,
                };
                assert_eq!(
                    source.native_surface_hint(),
                    expected,
                    "{variant:?} {pixel_format:?}",
                );
            }
        }
    }

    #[test]
    fn alpha_native_hint_requires_prores_4444_codec() {
        for (codec, expected) in [
            (
                VideoCodec::ProRes(mondrian_core::ProResVariant::R4444),
                true,
            ),
            (
                VideoCodec::ProRes(mondrian_core::ProResVariant::R4444Xq),
                true,
            ),
            (VideoCodec::ProRes(mondrian_core::ProResVariant::Hq), false),
            (VideoCodec::H265, false),
        ] {
            let mut stream = video_stream(0, PixelFormat::Yuva444p12le, true);
            stream.codec = codec;
            let source = PreviewDecodeSource::from_probed_stream(
                absolute_test_path("media/alpha.mov"),
                exact_fingerprint(17),
                &stream,
            )
            .unwrap();
            assert_eq!(source.permits_native_output(), expected);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn direct_native_hint_requires_representable_source_color_contract() {
        for (codec, pixel_format) in [
            (
                VideoCodec::ProRes(mondrian_core::ProResVariant::R4444),
                PixelFormat::Yuva444p12le,
            ),
            (VideoCodec::H265, PixelFormat::Yuv444p10le),
        ] {
            let mut stream = video_stream(0, pixel_format, true);
            stream.codec = codec;
            stream.codec_profile = VideoCodecProfile::Unknown;
            let source_for = |stream: &VideoStreamInfo| {
                PreviewDecodeSource::from_probed_stream(
                    absolute_test_path("media/native-color.mov"),
                    exact_fingerprint(17),
                    stream,
                )
                .expect("source sampling stays valid")
            };
            assert!(source_for(&stream).native_surface_hint().is_some());
            let tagged = stream.clone();
            stream.color_metadata = None;
            let source = source_for(&stream);
            assert_eq!(source.native_surface_hint(), None);
            assert_eq!(
                source.compact_cpu_yuv_hint(),
                PreviewCompactCpuYuvHint::from_pixel_format(pixel_format)
            );
            stream = tagged.clone();
            stream.color_metadata.as_mut().unwrap().transfer.code = 2;
            assert_eq!(source_for(&stream).native_surface_hint(), None);
            stream = tagged;
            stream.color_range = DecodedVideoRange::Full;
            assert_eq!(source_for(&stream).native_surface_hint(), None);
        }
    }

    #[test]
    fn prores_4444_alpha_retains_native_and_compact_cpu_contracts() {
        let mut prores = video_stream(6, PixelFormat::Yuva444p12le, true);
        prores.codec = VideoCodec::ProRes(mondrian_core::ProResVariant::R4444);
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/prores-4444.mov"),
            exact_fingerprint(17),
            &prores,
        )
        .expect("ProRes 4444 remains CPU-decodable");
        assert_eq!(source.alpha_presence(), PreviewDecodeAlphaPresence::Present);
        assert_eq!(
            source.native_surface_hint(),
            Some(PreviewNativeSurfaceHint::Yuva444p12)
        );
        assert!(source.permits_native_output());
        let hint = source.compact_cpu_yuv_hint().expect("compact straight-alpha CPU carrier");
        assert_eq!(hint, PreviewCompactCpuYuvHint::Yuva444p12le);
        assert_eq!(hint.retained_bytes_per_pixel(), 8);
        assert_eq!(
            source.cpu_rgba_retained_bytes_per_pixel(PreviewSourceColorContract::automatic(
                mondrian_core::ColorSpace::Rec709,
                DecodedVideoRange::Limited
            )),
            16
        );
        assert_eq!(
            hint.retained_bytes_for_extent(Resolution { width: 5, height: 3 }),
            4 * 256 * 3
        );
    }

    #[test]
    fn compact_420_admission_uses_aligned_chroma_extent_and_preserves_cpu_requirement() {
        for pixel in [
            PixelFormat::Yuv420p,
            PixelFormat::Yuv420p10le,
            PixelFormat::Nv12,
            PixelFormat::P010,
        ] {
            let source = PreviewDecodeSource::from_probed_stream(
                absolute_test_path("media/420.mp4"),
                exact_fingerprint(19),
                &video_stream(0, pixel, true),
            )
            .expect("proven 420 source");
            let hint = source.compact_cpu_yuv_hint().expect("compact 420 admission");
            assert_eq!(
                hint.retained_bytes_for_extent(Resolution { width: 5, height: 3 }),
                1792
            );
            for requirement in [
                PreviewDecodePayloadRequirement::NativeAllowed,
                PreviewDecodePayloadRequirement::CpuAddressable,
            ] {
                let actual = PreviewDecodeRepresentation::canonical(
                    &source,
                    requirement,
                    PreviewHardwareDecodeRequest::Auto,
                    PreviewRepresentationQuality::Full,
                    PreviewSourceColorContract::automatic(
                        ColorSpace::Rec709,
                        DecodedVideoRange::Limited,
                    ),
                )
                .expect("valid representation");
                assert_eq!(
                    actual,
                    if requirement == PreviewDecodePayloadRequirement::NativeAllowed {
                        PreviewDecodeRepresentation::CompactCpuYuv
                    } else {
                        PreviewDecodeRepresentation::NativeCpu
                    }
                );
            }
        }
    }

    #[test]
    fn cpu_field_payload_keeps_planes_without_admitting_native_surfaces() {
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/field-422.mov"),
            exact_fingerprint(19),
            &video_stream(0, PixelFormat::Yuv422p10le, true),
        )
        .expect("opaque 422 source");
        for hardware in [
            PreviewHardwareDecodeRequest::Auto,
            PreviewHardwareDecodeRequest::PreferGpuResident,
        ] {
            for (quality, expected) in [
                (
                    PreviewRepresentationQuality::Full,
                    PreviewDecodeRepresentation::CompactCpuYuv,
                ),
                (
                    PreviewRepresentationQuality::Reduced {
                        divisor: NonZeroU32::new(2).expect("two"),
                    },
                    PreviewDecodeRepresentation::ReducedCompactCpuYuv {
                        divisor: NonZeroU32::new(2).expect("two"),
                    },
                ),
            ] {
                assert_eq!(
                    PreviewDecodeRepresentation::canonical(
                        &source,
                        PreviewDecodePayloadRequirement::CpuYuvAllowed,
                        hardware,
                        quality,
                        source_color(),
                    )
                    .expect("CPU planes"),
                    expected,
                );
            }
        }
        assert!(matches!(
            PreviewDecodeRepresentation::canonical(
                &source,
                PreviewDecodePayloadRequirement::CpuYuvAllowed,
                PreviewHardwareDecodeRequest::RequireGpuResident,
                PreviewRepresentationQuality::Full,
                source_color(),
            ),
            Err(PreviewDecodeContractError::RequiredNativeOutputUnavailable { .. })
        ));
        assert_eq!(
            PreviewDecodeRepresentation::canonical(
                &source,
                PreviewDecodePayloadRequirement::CpuAddressable,
                PreviewHardwareDecodeRequest::PreferGpuResident,
                PreviewRepresentationQuality::Full,
                source_color(),
            )
            .expect("CPU RGB consumer"),
            PreviewDecodeRepresentation::NativeCpu,
        );
    }

    #[test]
    fn compact_cpu_yuv_extended_aligned_budget_preserves_full_chroma_rows() {
        for (hint, expected) in [
            (PreviewCompactCpuYuvHint::Yuv422p, 3072),
            (PreviewCompactCpuYuvHint::Yuv444p, 4608),
            (PreviewCompactCpuYuvHint::Yuv444p10le, 6912),
            (PreviewCompactCpuYuvHint::Yuv444p12le, 6912),
            (PreviewCompactCpuYuvHint::Yuv422p12le, 5376),
            (PreviewCompactCpuYuvHint::Yuv420p12le, 4352),
            (PreviewCompactCpuYuvHint::Yuv420p16le, 4352),
            (PreviewCompactCpuYuvHint::Yuv422p16le, 5376),
            (PreviewCompactCpuYuvHint::Yuv444p16le, 6912),
        ] {
            assert_eq!(
                hint.retained_bytes_for_extent(Resolution { width: 257, height: 3 }),
                expected
            );
        }
    }

    #[test]
    fn compact_cpu_yuv_extended_planar_layouts_are_admitted_without_rgb_expansion() {
        let mut rejected = Vec::new();
        for pixel in [
            PixelFormat::Yuv422p,
            PixelFormat::Yuv444p,
            PixelFormat::Yuv444p10le,
            PixelFormat::Yuv420p12le,
            PixelFormat::Yuv422p12le,
            PixelFormat::Yuv444p12le,
            PixelFormat::Yuv420p16le,
            PixelFormat::Yuv422p16le,
            PixelFormat::Yuv444p16le,
        ] {
            let mut stream = video_stream(9, pixel, true);
            stream.codec = VideoCodec::H264;
            stream.codec_profile = VideoCodecProfile::H264High444Predictive;
            let source = PreviewDecodeSource::from_probed_stream(
                absolute_test_path("media/planar.mp4"),
                exact_fingerprint(19),
                &stream,
            )
            .expect("explicit planar source");
            let representation = PreviewDecodeRepresentation::canonical(
                &source,
                PreviewDecodePayloadRequirement::NativeAllowed,
                PreviewHardwareDecodeRequest::PreferGpuResident,
                PreviewRepresentationQuality::Full,
                source_color(),
            )
            .expect("valid representation");
            if representation != PreviewDecodeRepresentation::CompactCpuYuv {
                rejected.push((pixel, representation));
            }
        }
        assert!(
            rejected.is_empty(),
            "planar software sources expanded to RGB: {rejected:?}"
        );
    }

    #[test]
    fn compact_cpu_yuv_hint_requires_exact_probed_layout() {
        let mut sony_422 = video_stream(8, PixelFormat::Yuv422p10le, true);
        sony_422.codec = VideoCodec::H264;
        sony_422.codec_profile = VideoCodecProfile::H264High422;
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/h264-high422.mp4"),
            exact_fingerprint(17),
            &sony_422,
        )
        .expect("H.264 High 4:2:2 source");
        assert_eq!(source.native_surface_hint(), None);
        assert_eq!(
            source.compact_cpu_yuv_hint(),
            Some(PreviewCompactCpuYuvHint::Yuv422p10le)
        );
        assert_eq!(
            source
                .compact_cpu_yuv_hint()
                .map(PreviewCompactCpuYuvHint::retained_bytes_per_pixel),
            Some(4)
        );
        assert_eq!(
            PreviewCompactCpuYuvHint::Yuv422p10le
                .retained_bytes_for_extent(Resolution { width: 3840, height: 2160 }),
            3840usize * 2160usize * 4
        );
        assert_eq!(
            PreviewCompactCpuYuvHint::Yuv422p10le
                .retained_bytes_for_extent(Resolution { width: 1921, height: 1080 }),
            8192usize * 1080usize
        );
        assert_eq!(
            PreviewDecodeRepresentation::canonical(
                &source,
                PreviewDecodePayloadRequirement::NativeAllowed,
                PreviewHardwareDecodeRequest::PreferHardwareDecode,
                PreviewRepresentationQuality::Full,
                source_color(),
            )
            .expect("GPU-capable Preview may retain compact software-decoded YUV"),
            PreviewDecodeRepresentation::CompactCpuYuv
        );
        let half_divisor = NonZeroU32::new(2).expect("divisor");
        assert_eq!(
            PreviewDecodeRepresentation::canonical(
                &source,
                PreviewDecodePayloadRequirement::NativeAllowed,
                PreviewHardwareDecodeRequest::PreferHardwareDecode,
                PreviewRepresentationQuality::Reduced { divisor: half_divisor },
                source_color(),
            )
            .expect("adaptive Preview must retain the compact YUV contract"),
            PreviewDecodeRepresentation::ReducedCompactCpuYuv { divisor: half_divisor }
        );
        assert_eq!(
            PreviewDecodeRepresentation::canonical(
                &source,
                PreviewDecodePayloadRequirement::CpuAddressable,
                PreviewHardwareDecodeRequest::PreferHardwareDecode,
                PreviewRepresentationQuality::Full,
                source_color(),
            )
            .expect("CPU consumers require RGB-addressable pixels"),
            PreviewDecodeRepresentation::NativeCpu
        );
        let linear_source_color = PreviewSourceColorContract::automatic(
            ColorSpace::LinearRec709,
            DecodedVideoRange::Limited,
        );
        assert_eq!(
            PreviewDecodeRepresentation::canonical(
                &source,
                PreviewDecodePayloadRequirement::NativeAllowed,
                PreviewHardwareDecodeRequest::PreferHardwareDecode,
                PreviewRepresentationQuality::Full,
                linear_source_color,
            )
            .expect("scene-linear sources keep their float CPU representation"),
            PreviewDecodeRepresentation::NativeCpu
        );

        let yuv444 = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/yuv444p10.mov"),
            exact_fingerprint(18),
            &video_stream(9, PixelFormat::Yuv444p10le, true),
        )
        .expect("10-bit 4:4:4 source");
        assert_eq!(
            yuv444.compact_cpu_yuv_hint(),
            Some(PreviewCompactCpuYuvHint::Yuv444p10le)
        );
    }

    #[test]
    fn unproven_sampling_incomplete_revision_and_relative_path_are_rejected() {
        let unproven = video_stream(2, PixelFormat::P010, false);
        assert!(matches!(
            PreviewDecodeSource::from_probed_stream(
                absolute_test_path("media/source.mov"),
                exact_fingerprint(11),
                &unproven,
            ),
            Err(PreviewDecodeContractError::UnprovenSourceSampling { stream_index: 2 })
        ));

        assert!(matches!(
            PreviewDecodeSource::from_frozen_cpu_stream(
                absolute_test_path("media/source.mov"),
                MediaFileFingerprint::default(),
                2,
                Resolution { width: 3840, height: 2160 },
            ),
            Err(PreviewDecodeContractError::IncompleteSourceRevision { .. })
        ));

        assert!(matches!(
            PreviewDecodeSource::from_frozen_cpu_stream(
                "relative/source.mov",
                exact_fingerprint(12),
                2,
                Resolution { width: 3840, height: 2160 },
            ),
            Err(PreviewDecodeContractError::RelativeSourcePath { .. })
        ));
    }

    #[test]
    fn still_picture_decode_targets_share_one_physical_key_and_leave_timed_edges_exact() {
        let unknown = PreviewDecodeSource::from_frozen_cpu_stream(
            absolute_test_path("media/original.exr"),
            exact_fingerprint(913),
            0,
            Resolution { width: 16, height: 16 },
        )
        .unwrap();
        let still = unknown.clone().with_still_image_source();
        let key = |source, sample| {
            PreviewDecodeKey::new(
                source,
                sample,
                PreviewDecodeRepresentation::NativeCpu,
                source_color(),
            )
        };
        let zero = SourceSampleTarget::covering(TimelineTime::ZERO);
        let logical = TimelineTime::new(4, 24).unwrap();
        let reverse = SourceSampleTarget::strict_predecessor(logical);
        let first = key(still.clone(), reverse).unwrap();
        let mut keys = std::collections::HashSet::new();
        for sample in [
            zero,
            reverse,
            SourceSampleTarget::covering(logical),
            SourceSampleTarget::strict_predecessor(TimelineTime::ZERO),
            SourceSampleTarget::covering(TimelineTime::new(-1, 24).unwrap()),
        ] {
            let next = first.at_source_sample(sample).unwrap();
            assert_eq!(next, key(still.clone(), sample).unwrap());
            let request = super::super::PreviewDecodeRequest::from_key(
                &next,
                super::super::PreviewDecodeAccessMode::PlaybackCursor,
            );
            assert!(request.still_image);
            assert_eq!(request.source_sample, zero);
            keys.insert(next);
        }
        assert_eq!(keys.len(), 1);
        let timed = key(unknown.clone(), reverse).unwrap();
        assert_eq!(timed.source_sample(), reverse);
        assert_ne!(timed.at_source_sample(zero).unwrap(), first);
        assert_ne!(
            timed.at_source_sample(SourceSampleTarget::covering(logical)).unwrap(),
            timed
        );
        assert!(timed
            .at_source_sample(SourceSampleTarget::strict_predecessor(TimelineTime::ZERO))
            .is_err());
    }

    #[test]
    fn still_source_identity_requires_explicit_frozen_kind_and_survives_request_projection() {
        let unknown = PreviewDecodeSource::from_frozen_cpu_stream(
            absolute_test_path("media/image.png"),
            exact_fingerprint(41),
            0,
            Resolution { width: 16, height: 16 },
        )
        .expect("frozen source without asset kind");
        assert!(
            !unknown.is_still_image(),
            "extensions are not source-kind authority"
        );
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/image.png"),
            exact_fingerprint(42),
            &video_stream(0, PixelFormat::P010, true),
        )
        .expect("probed sampling does not imply static time");
        assert!(!source.is_still_image());
        let still = source.with_still_image_source();
        assert!(still.is_still_image());
        assert!(still.native_surface_hint().is_none());
        assert!(still.compact_cpu_yuv_hint().is_none());
        let key = PreviewDecodeKey::new(
            still,
            mondrian_core::SourceSampleTarget::covering(mondrian_core::TimelineTime::ZERO),
            PreviewDecodeRepresentation::NativeCpu,
            super::super::PreviewSourceColorContract::automatic(
                mondrian_core::ColorSpace::Rec709,
                crate::DecodedVideoRange::Limited,
            ),
        )
        .expect("static CPU key");
        let request = super::super::PreviewDecodeRequest::from_key(
            &key,
            super::super::PreviewDecodeAccessMode::PlaybackCursor,
        );
        assert!(request.still_image);
        assert_eq!(
            request.access_mode,
            super::super::PreviewDecodeAccessMode::PlaybackCursor
        );
    }

    #[test]
    fn proxy_uses_output_stream_zero_and_profile_surface_instead_of_source_facts() {
        let original = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/source.mov"),
            exact_fingerprint(12),
            &video_stream(7, PixelFormat::P010, true),
        )
        .expect("valid original source");
        let proxy = PreviewDecodeSource::from_proxy_artifact(
            absolute_test_path("cache/proxy.mp4"),
            exact_fingerprint(13),
            &proxy_manifest(ProxyEncodingProfile::H264High8),
            Resolution { width: 1280, height: 720 },
        )
        .expect("valid proxy source");

        assert_eq!(original.video_stream_index(), 7);
        assert_eq!(
            original.native_surface_hint(),
            Some(PreviewNativeSurfaceHint::P010)
        );
        assert_eq!(proxy.video_stream_index(), 0);
        assert!(
            !proxy.is_still_image(),
            "generated video proxy retains video session identity"
        );
        assert_eq!(
            proxy.native_surface_hint(),
            Some(PreviewNativeSurfaceHint::Nv12)
        );
    }

    #[test]
    fn every_proxy_profile_has_one_explicit_native_surface_projection() {
        let cases = [
            (
                ProxyEncodingProfile::H264High8,
                Some(PreviewNativeSurfaceHint::Nv12),
            ),
            (
                ProxyEncodingProfile::H265Main10,
                Some(PreviewNativeSurfaceHint::P010),
            ),
            (ProxyEncodingProfile::DnxHrSq8, None),
            (ProxyEncodingProfile::DnxHrHqx10, None),
        ];
        for (index, (encoding, expected)) in cases.into_iter().enumerate() {
            let source = PreviewDecodeSource::from_proxy_artifact(
                absolute_test_path(format!("cache/proxy-{index}.mov")),
                exact_fingerprint(index as u64 + 20),
                &proxy_manifest(encoding),
                Resolution { width: 1280, height: 720 },
            )
            .expect("valid proxy source");
            assert_eq!(source.video_stream_index(), 0);
            assert_eq!(source.native_surface_hint(), expected);
            assert_eq!(source.alpha_presence(), PreviewDecodeAlphaPresence::Opaque);
        }
    }

    #[test]
    fn canonical_representation_separates_cpu_and_native_contracts() {
        let native_source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/source.mov"),
            exact_fingerprint(30),
            &video_stream(0, PixelFormat::P010, true),
        )
        .expect("valid native source");

        assert_eq!(
            PreviewDecodeRepresentation::canonical(
                &native_source,
                PreviewDecodePayloadRequirement::NativeAllowed,
                PreviewHardwareDecodeRequest::PreferGpuResident,
                PreviewRepresentationQuality::Full,
                source_color(),
            )
            .expect("native representation"),
            PreviewDecodeRepresentation::NativeSurface
        );
        assert_eq!(
            PreviewDecodeRepresentation::canonical(
                &native_source,
                PreviewDecodePayloadRequirement::CpuAddressable,
                PreviewHardwareDecodeRequest::PreferGpuResident,
                PreviewRepresentationQuality::Full,
                source_color(),
            )
            .expect("CPU representation"),
            PreviewDecodeRepresentation::NativeCpu
        );

        let alpha_source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/alpha.mov"),
            exact_fingerprint(31),
            &video_stream(0, PixelFormat::Rgba, true),
        )
        .expect("valid alpha source");
        assert_eq!(
            PreviewDecodeRepresentation::canonical(
                &alpha_source,
                PreviewDecodePayloadRequirement::NativeAllowed,
                PreviewHardwareDecodeRequest::PreferGpuResident,
                PreviewRepresentationQuality::Full,
                source_color(),
            )
            .expect("preferred native may safely downgrade"),
            PreviewDecodeRepresentation::NativeCpu
        );
        assert!(matches!(
            PreviewDecodeRepresentation::canonical(
                &alpha_source,
                PreviewDecodePayloadRequirement::NativeAllowed,
                PreviewHardwareDecodeRequest::RequireGpuResident,
                PreviewRepresentationQuality::Full,
                source_color(),
            ),
            Err(PreviewDecodeContractError::RequiredNativeOutputUnavailable { .. })
        ));
    }

    #[test]
    fn representation_extents_come_from_source_not_output() {
        let source_extent = Resolution { width: 3840, height: 2160 };
        let native = PreviewDecodeRepresentation::NativeCpu;
        assert_eq!(
            native.maximum_dimensions_for_source(source_extent),
            (Some(3840), Some(2160))
        );
        let proxy = PreviewDecodeRepresentation::Proxy(Resolution { width: 1280, height: 720 });
        assert_eq!(
            proxy.extent_for_source(source_extent),
            Resolution { width: 1280, height: 720 }
        );
        let half =
            PreviewDecodeRepresentation::Reduced { divisor: NonZeroU32::new(2).expect("divisor") };
        assert_eq!(
            half.extent_for_source(source_extent),
            Resolution { width: 1920, height: 1080 }
        );
        assert_eq!(
            half.maximum_dimensions_for_source(source_extent),
            (Some(1920), Some(1080))
        );
        let quarter =
            PreviewDecodeRepresentation::Reduced { divisor: NonZeroU32::new(4).expect("divisor") };
        assert_eq!(
            quarter.materialization_extent_for_source(source_extent),
            Resolution { width: 960, height: 540 }
        );
        assert!(
            half.is_cpu_addressable(),
            "reduced CPU representations remain CPU-addressable"
        );
        assert!(!half.is_native_surface());
        let compact_half = PreviewDecodeRepresentation::ReducedCompactCpuYuv {
            divisor: NonZeroU32::new(2).expect("divisor"),
        };
        assert_eq!(
            compact_half.extent_for_source(source_extent),
            half.extent_for_source(source_extent)
        );
        assert!(compact_half.is_compact_cpu_yuv());
    }

    #[test]
    fn reduced_quality_resolves_to_a_reduced_cpu_representation() {
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/reduced.mov"),
            exact_fingerprint(33),
            &video_stream(0, PixelFormat::Nv12, true),
        )
        .expect("valid source");
        assert_eq!(
            PreviewDecodeRepresentation::canonical(
                &source,
                PreviewDecodePayloadRequirement::NativeAllowed,
                PreviewHardwareDecodeRequest::Auto,
                PreviewRepresentationQuality::Reduced {
                    divisor: NonZeroU32::new(2).expect("divisor"),
                },
                source_color(),
            )
            .expect("reduced compact CPU representation"),
            PreviewDecodeRepresentation::ReducedCompactCpuYuv {
                divisor: NonZeroU32::new(2).expect("divisor")
            }
        );
        assert_eq!(
            PreviewDecodeRepresentation::canonical(
                &source,
                PreviewDecodePayloadRequirement::CpuAddressable,
                PreviewHardwareDecodeRequest::Auto,
                PreviewRepresentationQuality::Reduced { divisor: NonZeroU32::MIN },
                source_color(),
            ),
            Err(PreviewDecodeContractError::IdentityReducedRepresentation)
        );
        // A native-capable source still prefers its decoder-native surface;
        // the reduced raster is a CPU quality fallback, not a native contract.
        let native_source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/native.mov"),
            exact_fingerprint(34),
            &video_stream(0, PixelFormat::Nv12, true),
        )
        .expect("valid native source");
        assert_eq!(
            PreviewDecodeRepresentation::canonical(
                &native_source,
                PreviewDecodePayloadRequirement::NativeAllowed,
                PreviewHardwareDecodeRequest::PreferGpuResident,
                PreviewRepresentationQuality::Reduced {
                    divisor: NonZeroU32::new(4).expect("divisor"),
                },
                source_color(),
            )
            .expect("native surface preference wins over reduced quality"),
            PreviewDecodeRepresentation::NativeSurface
        );
    }

    #[test]
    fn full_and_reduced_representations_are_distinct_cache_identities() {
        let source_extent = Resolution { width: 3840, height: 2160 };
        let full = PreviewDecodeRepresentation::NativeCpu;
        let half =
            PreviewDecodeRepresentation::Reduced { divisor: NonZeroU32::new(2).expect("divisor") };
        let quarter =
            PreviewDecodeRepresentation::Reduced { divisor: NonZeroU32::new(4).expect("divisor") };
        assert_ne!(full, half);
        assert_ne!(half, quarter);
        assert_ne!(full, quarter);
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/identity.mov"),
            exact_fingerprint(35),
            &video_stream(0, PixelFormat::Yuv420p, true),
        )
        .expect("valid source");
        let color =
            PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited);
        let full_key = PreviewDecodeKey::new(
            source.clone(),
            SourceSampleTarget::covering(TimelineTime::new(0, 1).expect("origin")),
            full,
            color,
        )
        .expect("full key");
        let half_key = PreviewDecodeKey::new(
            source.clone(),
            SourceSampleTarget::covering(TimelineTime::new(0, 1).expect("origin")),
            half,
            color,
        )
        .expect("half key");
        assert_ne!(
            full_key, half_key,
            "Full and Reduced are distinct decode-policy identities and must cache independently"
        );
        assert_eq!(
            full_key.representation().extent_for_source(source_extent).width,
            3840
        );
        assert_eq!(
            half_key.representation().extent_for_source(source_extent).width,
            1920
        );
    }

    #[test]
    fn field_processing_is_part_of_decode_identity_and_blocks_native_surfaces() {
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/interlaced.mov"),
            exact_fingerprint(135),
            &video_stream(0, PixelFormat::Nv12, true),
        )
        .expect("valid source");
        let base = PreviewDecodeKey::new(
            source.clone(),
            SourceSampleTarget::covering(TimelineTime::ZERO),
            PreviewDecodeRepresentation::NativeCpu,
            source_color(),
        )
        .expect("base key");
        let tff = base
            .clone()
            .with_field_processing(
                super::super::PreviewSourceFieldProcessing::MotionAdaptiveFieldRate {
                    dominance: mondrian_core::PictureFieldDominance::TopFirst,
                },
            )
            .expect("CPU field processing");
        let bff = base
            .clone()
            .with_field_processing(
                super::super::PreviewSourceFieldProcessing::MotionAdaptiveFieldRate {
                    dominance: mondrian_core::PictureFieldDominance::BottomFirst,
                },
            )
            .expect("CPU field processing");
        assert_ne!(base, tff);
        assert_ne!(tff, bff);

        let native = PreviewDecodeKey::new(
            source,
            SourceSampleTarget::covering(TimelineTime::ZERO),
            PreviewDecodeRepresentation::NativeSurface,
            source_color(),
        )
        .expect("native key");
        assert_eq!(
            native.with_field_processing(
                super::super::PreviewSourceFieldProcessing::MotionAdaptiveFieldRate {
                    dominance: mondrian_core::PictureFieldDominance::TopFirst,
                }
            ),
            Err(PreviewDecodeContractError::DeinterlaceRequiresCpuAddressablePayload)
        );
    }

    #[test]
    fn decode_key_rejects_duplicate_or_empty_representation_identities() {
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/invalid-representation.mov"),
            exact_fingerprint(36),
            &video_stream(0, PixelFormat::Yuv420p, true),
        )
        .expect("valid source");
        let sample = SourceSampleTarget::covering(TimelineTime::ZERO);
        let color =
            PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited);

        assert_eq!(
            PreviewDecodeKey::new(
                source.clone(),
                sample,
                PreviewDecodeRepresentation::Reduced { divisor: NonZeroU32::MIN },
                color,
            ),
            Err(PreviewDecodeContractError::IdentityReducedRepresentation)
        );
        assert_eq!(
            PreviewDecodeKey::new(
                source,
                sample,
                PreviewDecodeRepresentation::Proxy(Resolution { width: 0, height: 720 }),
                color,
            ),
            Err(PreviewDecodeContractError::EmptyDecodeExtent { width: 0, height: 720 })
        );
    }

    #[test]
    fn key_rejects_negative_time_and_legacy_request_projection_is_exact() {
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/source.mov"),
            exact_fingerprint(40),
            &video_stream(5, PixelFormat::Yuv420p, true),
        )
        .expect("valid source");
        let representation = PreviewDecodeRepresentation::NativeCpu;
        assert!(matches!(
            PreviewDecodeKey::new(
                source.clone(),
                SourceSampleTarget::covering(
                    TimelineTime::new(-1, 1).expect("valid negative rational"),
                ),
                representation,
                source_color(),
            ),
            Err(PreviewDecodeContractError::NegativeSourceTime { .. })
        ));

        let key = PreviewDecodeKey::new(
            source,
            SourceSampleTarget::covering(TimelineTime::new(1, 2).expect("valid source time")),
            representation,
            source_color(),
        )
        .expect("valid decode key");
        let request = super::super::PreviewDecodeRequest::from_key(
            &key,
            super::super::PreviewDecodeAccessMode::PlaybackCursor,
        );

        assert_eq!(request.path, key.source().path());
        assert_eq!(
            request.video_stream_index,
            Some(key.source().video_stream_index())
        );
        assert_eq!(request.fingerprint, Some(key.source().fingerprint()));
        assert_eq!(request.source_sample, key.source_sample());
        assert_eq!(request.max_width, Some(3840));
        assert_eq!(request.max_height, Some(2160));
        assert_eq!(request.source_color, key.source_color());
    }

    #[test]
    fn key_identity_distinguishes_covering_and_strict_predecessor_targets() {
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/source.mov"),
            exact_fingerprint(41),
            &video_stream(5, PixelFormat::Yuv420p, true),
        )
        .expect("valid source");
        let representation = PreviewDecodeRepresentation::NativeCpu;
        let source_time = TimelineTime::new(1, 1).expect("valid source time");
        let covering = PreviewDecodeKey::new(
            source.clone(),
            SourceSampleTarget::covering(source_time),
            representation,
            source_color(),
        )
        .expect("covering key");
        let strict = PreviewDecodeKey::new(
            source.clone(),
            SourceSampleTarget::strict_predecessor(source_time),
            representation,
            source_color(),
        )
        .expect("strict predecessor key");

        assert_ne!(covering, strict);
        assert!(matches!(
            PreviewDecodeKey::new(
                source,
                SourceSampleTarget::strict_predecessor(TimelineTime::ZERO),
                representation,
                source_color(),
            ),
            Err(PreviewDecodeContractError::SourceSampleBeforeOrigin { .. })
        ));
    }

    #[test]
    fn data_texture_decode_key_accepts_only_cpu_rgb_representations() {
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/data-texture.mov"),
            exact_fingerprint(42),
            &video_stream(0, PixelFormat::Yuv422p10le, true),
        )
        .expect("valid source with compact-YUV evidence");
        let sample = SourceSampleTarget::covering(TimelineTime::ZERO);
        let data = PreviewSourceColorContract::data_texture(
            super::super::DecodedVideoRangeContract::OverrideFull,
        );

        PreviewDecodeKey::new(
            source.clone(),
            sample,
            PreviewDecodeRepresentation::NativeCpu,
            data,
        )
        .expect("CPU-addressable RGB is the exact DataTexture route");
        for representation in [
            PreviewDecodeRepresentation::NativeSurface,
            PreviewDecodeRepresentation::CompactCpuYuv,
            PreviewDecodeRepresentation::Proxy(Resolution { width: 960, height: 540 }),
        ] {
            assert_eq!(
                PreviewDecodeKey::new(source.clone(), sample, representation, data),
                Err(PreviewDecodeContractError::DataTextureRequiresCpuRgb),
                "{representation:?} must not reinterpret technical channels"
            );
        }
    }

    #[test]
    fn camera_raw_author_controls_rotate_decode_identity_and_request_projection() {
        let source = PreviewDecodeSource::from_probed_stream(
            absolute_test_path("media/frame.dng"),
            exact_fingerprint(43),
            &video_stream(0, PixelFormat::BayerRggb16le, true),
        )
        .expect("valid RAW source");
        let sample = SourceSampleTarget::covering(TimelineTime::ZERO);
        let color = PreviewSourceColorContract::automatic(
            ColorSpace::LinearRec709,
            super::super::DecodedVideoRange::Full,
        );
        let base_intent =
            CameraRawDecodeIntent::new(CameraRawAdapter::Dng, CameraRawInterpretation::default())
                .expect("base RAW intent");
        let raised_intent = CameraRawDecodeIntent::new(
            CameraRawAdapter::Dng,
            CameraRawInterpretation {
                exposure_millistops: 1_000,
                ..CameraRawInterpretation::default()
            },
        )
        .expect("raised RAW intent");
        let base = PreviewDecodeKey::new_camera_raw(
            source.clone(),
            sample,
            PreviewDecodeRepresentation::NativeCpu,
            color,
            base_intent,
        )
        .expect("base RAW key");
        let raised = PreviewDecodeKey::new_camera_raw(
            source.clone(),
            sample,
            PreviewDecodeRepresentation::NativeCpu,
            color,
            raised_intent,
        )
        .expect("raised RAW key");

        assert_ne!(base, raised);
        assert_eq!(base.camera_raw(), Some(base_intent));
        let historical = base
            .at_source_sample(SourceSampleTarget::covering(
                TimelineTime::new(1, 2).unwrap(),
            ))
            .unwrap();
        assert!(historical.same_configuration(&base));
        assert_eq!(historical.camera_raw(), Some(base_intent));
        assert_eq!(
            super::super::PreviewDecodeRequest::from_key(
                &historical,
                super::super::PreviewDecodeAccessMode::RandomAccessStillFrame
            )
            .camera_raw,
            Some(base_intent)
        );

        assert_eq!(
            super::super::PreviewDecodeRequest::from_key(
                &base,
                super::super::PreviewDecodeAccessMode::RandomAccessStillFrame,
            )
            .camera_raw,
            Some(base_intent)
        );
        assert_eq!(
            PreviewDecodeKey::new_camera_raw(
                source,
                sample,
                PreviewDecodeRepresentation::NativeSurface,
                color,
                base_intent,
            ),
            Err(PreviewDecodeContractError::CameraRawRequiresCpuFloat)
        );
    }
}
