//! Decoded CPU source-frame admission and input-color preparation.
//!
//! Media owns decode payload evidence. This Module validates that evidence,
//! normalizes coverage, and binds the exact renderer input transform once so
//! Preview and Export cannot reinterpret the same payload independently.

use std::sync::{Arc, OnceLock, Weak};

use mondrian_core::timeline_data::AlphaInterpretation;
use mondrian_core::types::{ColorSpace, WorkingColorSpace};
use mondrian_core::{ColorFrameAlpha, WorkingRgbaF32Frame};
use mondrian_media::{
    DecodedRgbaAlphaMode, DecodedRgbaEncoding, DecodedRgbaFrameContract, FloatRgbaFrame, RgbaFrame,
    Unorm16RgbaFrame,
};

use crate::color_frame::{
    into_rgba_f32_pixels, normalize_rgba8_alpha, normalize_rgba_f32_alpha, CpuColorFrame,
    CpuEncodedColorFrame, CpuEncodedFloatColorFrame, CpuEncodedUnorm16ColorFrame,
    CpuSourceColorFrame, LinearFloatSource, SourceAlphaInterpretationError,
};
use crate::color_stage::execute_cpu_source_input_stage_with_session;
use crate::color_transform::{
    RenderColorTransformDiagnostics, RenderColorTransformError, RenderCpuColorExecutionSession,
    RenderInputTransform,
};

#[derive(Debug, Clone)]
enum DecodedCpuSourcePixels {
    Rgba8(Arc<Vec<u8>>),
    Rgba16(Arc<Vec<u16>>),
    RgbaF32(Arc<Vec<f32>>),
}

/// One decoded CPU RGBA payload retaining its media-owned frame contract.
///
/// Callers construct this value from the typed Media payload. Pixel storage and
/// contract fields stay private so the preparation Module remains the only
/// place that classifies encoded versus linear samples.
#[derive(Debug, Clone)]
pub struct DecodedCpuSourceFrame {
    width: u32,
    height: u32,
    color_contract: DecodedRgbaFrameContract,
    pixels: DecodedCpuSourcePixels,
}

/// Non-owning identity of one immutable decoded CPU payload and its interpretation.
#[derive(Debug)]
pub struct DecodedCpuSourceReuseToken {
    width: u32,
    height: u32,
    color_contract: DecodedRgbaFrameContract,
    pixels: WeakDecodedCpuSourcePixels,
}

#[derive(Debug)]
enum WeakDecodedCpuSourcePixels {
    Rgba8(Weak<Vec<u8>>),
    Rgba16(Weak<Vec<u16>>),
    RgbaF32(Weak<Vec<f32>>),
}

impl DecodedCpuSourceFrame {
    /// Required logical bytes for one complete Float32 working RGBA image.
    pub fn working_rgba_bytes(&self) -> Option<usize> {
        (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(std::mem::size_of::<[f32; 4]>())
    }

    /// Identify this physical allocation without retaining its pixel data.
    pub fn reuse_token(&self) -> DecodedCpuSourceReuseToken {
        let pixels = match &self.pixels {
            DecodedCpuSourcePixels::Rgba8(data) => {
                WeakDecodedCpuSourcePixels::Rgba8(Arc::downgrade(data))
            }
            DecodedCpuSourcePixels::Rgba16(data) => {
                WeakDecodedCpuSourcePixels::Rgba16(Arc::downgrade(data))
            }
            DecodedCpuSourcePixels::RgbaF32(data) => {
                WeakDecodedCpuSourcePixels::RgbaF32(Arc::downgrade(data))
            }
        };
        DecodedCpuSourceReuseToken {
            width: self.width,
            height: self.height,
            color_contract: self.color_contract,
            pixels,
        }
    }
}

impl PartialEq for DecodedCpuSourceReuseToken {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width
            && self.height == other.height
            && self.color_contract == other.color_contract
            && match (&self.pixels, &other.pixels) {
                (WeakDecodedCpuSourcePixels::Rgba8(a), WeakDecodedCpuSourcePixels::Rgba8(b)) => {
                    a.ptr_eq(b)
                }
                (WeakDecodedCpuSourcePixels::Rgba16(a), WeakDecodedCpuSourcePixels::Rgba16(b)) => {
                    a.ptr_eq(b)
                }
                (
                    WeakDecodedCpuSourcePixels::RgbaF32(a),
                    WeakDecodedCpuSourcePixels::RgbaF32(b),
                ) => a.ptr_eq(b),
                _ => false,
            }
    }
}

impl Eq for DecodedCpuSourceReuseToken {}

impl From<RgbaFrame> for DecodedCpuSourceFrame {
    fn from(frame: RgbaFrame) -> Self {
        let width = frame.width;
        let height = frame.height;
        let color_contract = frame.color_contract;
        Self {
            width,
            height,
            color_contract,
            pixels: DecodedCpuSourcePixels::Rgba8(frame.into_shared_data()),
        }
    }
}

impl From<FloatRgbaFrame> for DecodedCpuSourceFrame {
    fn from(frame: FloatRgbaFrame) -> Self {
        let width = frame.width;
        let height = frame.height;
        let color_contract = frame.color_contract;
        Self {
            width,
            height,
            color_contract,
            pixels: DecodedCpuSourcePixels::RgbaF32(frame.into_shared_data()),
        }
    }
}

impl From<Unorm16RgbaFrame> for DecodedCpuSourceFrame {
    fn from(frame: Unorm16RgbaFrame) -> Self {
        let width = frame.width;
        let height = frame.height;
        let color_contract = frame.color_contract;
        Self {
            width,
            height,
            color_contract,
            pixels: DecodedCpuSourcePixels::Rgba16(frame.into_shared_data()),
        }
    }
}

/// How one decoded source enters the Sequence working domain.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SourceFramePreparationIntent {
    /// Execute the exact source-to-working color transform.
    ColorManaged(RenderInputTransform),
    /// Preserve normalized numeric channels and bypass every OCIO processor.
    DataTexture {
        /// Working identity assigned only after the explicit numeric bypass.
        working_color_space: WorkingColorSpace,
    },
}

impl From<RenderInputTransform> for SourceFramePreparationIntent {
    fn from(transform: RenderInputTransform) -> Self {
        Self::ColorManaged(transform)
    }
}

impl SourceFramePreparationIntent {
    /// Build an explicit non-color data-texture bypass intent.
    pub const fn data_texture(working_color_space: WorkingColorSpace) -> Self {
        Self::DataTexture { working_color_space }
    }

    /// Working domain produced by either execution route.
    pub const fn working_color_space(&self) -> WorkingColorSpace {
        match self {
            Self::ColorManaged(transform) => transform.working_color_space,
            Self::DataTexture { working_color_space } => *working_color_space,
        }
    }

    /// Borrow the color transform only when this is a color-managed route.
    pub const fn color_transform(&self) -> Option<&RenderInputTransform> {
        match self {
            Self::ColorManaged(transform) => Some(transform),
            Self::DataTexture { .. } => None,
        }
    }

    /// Whether the source must bypass OCIO as numeric data.
    pub const fn is_data_texture(&self) -> bool {
        matches!(self, Self::DataTexture { .. })
    }
}

/// A validated, coverage-normalized source frame bound to one exact preparation intent.
#[derive(Debug, Clone)]
pub enum PreparedSourceFrame {
    /// A color-managed source bound atomically to its source-to-working transform.
    ColorManaged {
        source: Arc<CpuSourceColorFrame>,
        transform: RenderInputTransform,
        sampling: mondrian_core::ImageSampling,
    },
    /// A normalized numeric payload that bypasses every OCIO processor.
    DataTexture {
        frame: CpuColorFrame,
        working_color_space: WorkingColorSpace,
    },
}

/// CPU working result of executing one prepared source route.
#[derive(Debug, Clone)]
pub struct PreparedSourceFrameExecution {
    /// Working frame produced by the color transform or explicit numeric bypass.
    pub frame: CpuColorFrame,
    /// OCIO execution evidence; absent exactly for a DataTexture bypass.
    pub color_diagnostics: Option<RenderColorTransformDiagnostics>,
    /// Executed renderer color stages; empty exactly for a DataTexture bypass.
    pub stage_diagnostics: crate::RenderColorStageDiagnostics,
}

/// The Preview media owner's prepared source and its one shared CPU conversion.
#[derive(Debug, Clone)]
pub struct CachedPreparedSourceFrame(Arc<CachedPreparedSourceFrameInner>);

#[derive(Debug)]
struct CachedPreparedSourceFrameInner {
    source: PreparedSourceFrame,
    working: OnceLock<Result<CpuColorFrame, Arc<RenderColorTransformError>>>,
}

impl CachedPreparedSourceFrame {
    pub fn new(source: PreparedSourceFrame) -> Self {
        Self(Arc::new(CachedPreparedSourceFrameInner {
            source,
            working: OnceLock::new(),
        }))
    }

    pub fn source(&self) -> &PreparedSourceFrame {
        &self.0.source
    }

    pub fn working_frame(
        &self,
        session: &mut RenderCpuColorExecutionSession,
    ) -> Result<PreparedSourceFrameExecution, Arc<RenderColorTransformError>> {
        let mut color_diagnostics = None;
        let mut stage_diagnostics = crate::RenderColorStageDiagnostics::default();
        let frame = self
            .0
            .working
            .get_or_init(|| {
                self.source()
                    .execute_cpu_with_session(session)
                    .map(|output| {
                        // Attribute the actual conversion to its initializing consumer.
                        color_diagnostics = output.color_diagnostics;
                        stage_diagnostics = output.stage_diagnostics;
                        output.frame
                    })
                    .map_err(Arc::new)
            })
            .as_ref()
            .map_err(Arc::clone)?;
        Ok(PreparedSourceFrameExecution {
            frame: frame.clone(),
            color_diagnostics,
            stage_diagnostics,
        })
    }
}

impl PreparedSourceFrame {
    /// Bind an already typed and coverage-normalized renderer source.
    ///
    /// Generated sources and tests may already own a renderer frame rather than
    /// a Media decode payload. File-backed decoded media must enter through
    /// [`prepare_decoded_cpu_source_frame`] so its media contract is validated.
    pub fn from_typed_source(
        source: impl Into<CpuSourceColorFrame>,
        input_transform: RenderInputTransform,
        sampling: mondrian_core::ImageSampling,
    ) -> Self {
        Self::ColorManaged {
            source: Arc::new(source.into()),
            transform: input_transform,
            sampling,
        }
    }

    /// Source raster extent retained by this prepared value.
    pub fn extent(&self) -> (u32, u32) {
        let descriptor = match self {
            Self::ColorManaged { source, .. } => source.descriptor(),
            Self::DataTexture { frame, .. } => frame.descriptor(),
        };
        (descriptor.width, descriptor.height)
    }

    /// Sampling of the eventual working value, without executing its color transform.
    pub fn sampling(&self) -> mondrian_core::ImageSampling {
        match self {
            Self::ColorManaged { sampling, .. } => *sampling,
            Self::DataTexture { frame, .. } => frame.rgba_f32().sampling,
        }
    }

    /// CPU bytes retained by the decoded/prepared payload.
    pub fn retained_bytes(&self) -> usize {
        match self {
            Self::ColorManaged { source, .. } => source.retained_bytes(),
            Self::DataTexture { frame, .. } => {
                frame.descriptor().pixel_count().saturating_mul(std::mem::size_of::<[f32; 4]>())
            }
        }
    }

    /// Borrow the typed color-managed source, if this route uses OCIO.
    pub fn color_managed_source(&self) -> Option<&CpuSourceColorFrame> {
        match self {
            Self::ColorManaged { source, .. } => Some(source.as_ref()),
            Self::DataTexture { .. } => None,
        }
    }

    /// Whether this prepared source is an explicit numeric DataTexture bypass.
    pub const fn is_data_texture(&self) -> bool {
        matches!(self, Self::DataTexture { .. })
    }

    /// Clone the normalized numeric payload for the compositor-owned typed
    /// DataTexture upload seam.
    ///
    /// The returned frame carries a working-space storage descriptor only so
    /// the existing float frame container can own its pixels. Consumers must
    /// preserve the accompanying DataTexture route identity and must not pass
    /// it through a color transform.
    pub fn data_texture_frame(&self) -> Option<CpuColorFrame> {
        match self {
            Self::DataTexture { frame, .. } => Some(frame.clone()),
            Self::ColorManaged { .. } => None,
        }
    }

    /// Working domain produced by this prepared route.
    pub fn working_color_space(&self) -> WorkingColorSpace {
        match self {
            Self::ColorManaged { transform, .. } => transform.working_color_space,
            Self::DataTexture { working_color_space, .. } => *working_color_space,
        }
    }

    /// Clone the GPU-capable color-managed source and transform.
    ///
    /// Data textures deliberately return `None`: their GPU route is the
    /// compositor-owned typed numeric upload exposed by
    /// [`Self::data_texture_frame`], never a color input transform.
    pub fn color_managed_gpu_input(
        &self,
    ) -> Option<(Arc<CpuSourceColorFrame>, RenderInputTransform)> {
        match self {
            Self::ColorManaged { source, transform, .. } => {
                Some((Arc::clone(source), transform.clone()))
            }
            Self::DataTexture { .. } => None,
        }
    }

    /// Execute this prepared source through its exact CPU route.
    pub fn execute_cpu_with_session(
        &self,
        session: &mut RenderCpuColorExecutionSession,
    ) -> Result<PreparedSourceFrameExecution, RenderColorTransformError> {
        match self {
            Self::ColorManaged { source, transform, sampling } => {
                let execution = execute_cpu_source_input_stage_with_session(
                    source.as_ref(),
                    transform,
                    *sampling,
                    session,
                )?;
                Ok(PreparedSourceFrameExecution {
                    frame: execution.result.frame,
                    color_diagnostics: Some(execution.result.diagnostics),
                    stage_diagnostics: execution.stage_diagnostics,
                })
            }
            Self::DataTexture { frame, .. } => Ok(PreparedSourceFrameExecution {
                frame: frame.clone(),
                color_diagnostics: None,
                stage_diagnostics: crate::RenderColorStageDiagnostics::default(),
            }),
        }
    }
}

/// Failure to admit and normalize a decoded CPU source frame.
#[derive(Debug, PartialEq, thiserror::Error)]
pub enum SourceFramePreparationError {
    /// The decoded extent cannot be represented as an RGBA component count.
    #[error("decoded RGBA extent {width}x{height} overflows the component count")]
    ComponentCountOverflow {
        /// Decoded width.
        width: u32,
        /// Decoded height.
        height: u32,
    },
    /// The payload length contradicts its decoded extent.
    #[error(
        "decoded RGBA component count mismatch for {width}x{height}: expected {expected}, got {actual}"
    )]
    ComponentCountMismatch {
        /// Decoded width.
        width: u32,
        /// Decoded height.
        height: u32,
        /// Required scalar component count.
        expected: usize,
        /// Actual scalar component count.
        actual: usize,
    },
    /// An eight-bit decode payload claimed scene-linear source samples.
    #[error("decoded RGBA8 payload cannot claim source-linear RGB")]
    Rgba8MarkedSourceLinear,
    /// A normalized integer payload claimed scene-linear samples.
    #[error("decoded RGBA16 UNORM payload cannot claim source-linear RGB")]
    Rgba16MarkedSourceLinear,
    /// A color-managed intent was paired with an explicit data-texture decode.
    #[error("decoded data-texture payload cannot enter a color-managed source transform")]
    DataTextureEnteredColorTransform,
    /// A DataTexture intent was paired with a color-managed decode contract.
    #[error("data-texture bypass requires an explicit decoded data-texture contract")]
    ColorPayloadEnteredDataTextureBypass,
    /// A decoded data-texture contract carried a color encoding classification.
    #[error("decoded data-texture payload must carry DataTexture encoding, got {encoding:?}")]
    InvalidDataTextureEncoding {
        /// Contradictory decoded encoding.
        encoding: DecodedRgbaEncoding,
    },
    /// A float payload claimed linear samples under a non-linear color identity.
    #[error(
        "decoded float RGBA contract marks non-linear color space {color_space:?} as source-linear"
    )]
    NonLinearIdentityMarkedSourceLinear {
        /// Contradictory source identity.
        color_space: ColorSpace,
    },
    /// Decoded coverage could not be normalized to the public straight-alpha contract.
    #[error(transparent)]
    Alpha(#[from] SourceAlphaInterpretationError),
    /// An associated Float raster contains a non-finite channel.
    #[error("decoded associated Float RGBA contains a non-finite channel")]
    InvalidAssociatedFloatSample,
    /// The selected input transform needs straight RGB that the source cannot represent.
    #[error(transparent)]
    AssociatedAlphaConversion(#[from] mondrian_effects::EffectFloatFrameError),
}

/// Validate, classify, normalize, and bind one decoded CPU source frame.
pub fn prepare_decoded_cpu_source_frame(
    decoded: impl Into<DecodedCpuSourceFrame>,
    alpha_interpretation: AlphaInterpretation,
    intent: impl Into<SourceFramePreparationIntent>,
    sampling: mondrian_core::ImageSampling,
) -> Result<PreparedSourceFrame, SourceFramePreparationError> {
    let decoded = decoded.into();
    let intent = intent.into();
    let expected_components = expected_rgba_components(decoded.width, decoded.height)?;
    let source_color_space = decoded.color_contract.source.color_space();

    match (
        decoded.color_contract.source.is_data_texture(),
        intent.is_data_texture(),
    ) {
        (true, false) => {
            return Err(SourceFramePreparationError::DataTextureEnteredColorTransform);
        }
        (false, true) => {
            return Err(SourceFramePreparationError::ColorPayloadEnteredDataTextureBypass);
        }
        _ => {}
    }

    if intent.is_data_texture() {
        if decoded.color_contract.encoding != DecodedRgbaEncoding::DataTexture {
            return Err(SourceFramePreparationError::InvalidDataTextureEncoding {
                encoding: decoded.color_contract.encoding,
            });
        }
        let frame = prepare_data_texture_frame(
            decoded,
            expected_components,
            alpha_interpretation,
            intent.working_color_space(),
            sampling,
        )?;
        return Ok(PreparedSourceFrame::DataTexture {
            frame,
            working_color_space: intent.working_color_space(),
        });
    }

    let color_space = source_color_space
        .ok_or(SourceFramePreparationError::ColorPayloadEnteredDataTextureBypass)?;

    let SourceFramePreparationIntent::ColorManaged(transform) = intent else {
        return Err(SourceFramePreparationError::ColorPayloadEnteredDataTextureBypass);
    };
    let associated_float = matches!(decoded.pixels, DecodedCpuSourcePixels::RgbaF32(_))
        && match alpha_interpretation {
            AlphaInterpretation::Auto => {
                decoded.color_contract.alpha_mode == DecodedRgbaAlphaMode::Premultiplied
            }
            AlphaInterpretation::Premultiplied => true,
            AlphaInterpretation::Straight | AlphaInterpretation::Ignore => false,
        };
    let keep_associated = associated_float
        && decoded.color_contract.encoding == DecodedRgbaEncoding::SourceLinearRgb
        && transform.preserves_associated_linear_source(color_space.into());

    let source = match decoded.pixels {
        DecodedCpuSourcePixels::Rgba8(data) => {
            validate_component_count(
                decoded.width,
                decoded.height,
                expected_components,
                data.len(),
            )?;
            if decoded.color_contract.encoding != DecodedRgbaEncoding::SourceEncodedRgb {
                return Err(SourceFramePreparationError::Rgba8MarkedSourceLinear);
            }
            CpuSourceColorFrame::from(CpuEncodedColorFrame::source_rgba8_shared(
                decoded.width,
                decoded.height,
                color_space,
                data,
            ))
        }
        DecodedCpuSourcePixels::Rgba16(data) => {
            validate_component_count(
                decoded.width,
                decoded.height,
                expected_components,
                data.len(),
            )?;
            if decoded.color_contract.encoding != DecodedRgbaEncoding::SourceEncodedRgb {
                return Err(SourceFramePreparationError::Rgba16MarkedSourceLinear);
            }
            CpuSourceColorFrame::from(CpuEncodedUnorm16ColorFrame::source_shared(
                decoded.width,
                decoded.height,
                color_space,
                data,
            ))
        }
        DecodedCpuSourcePixels::RgbaF32(data) => {
            validate_component_count(
                decoded.width,
                decoded.height,
                expected_components,
                data.len(),
            )?;
            let data = if keep_associated {
                if !ColorFrameAlpha::PremultipliedFloat.admits_rgba_f32(data.as_chunks::<4>().0) {
                    return Err(SourceFramePreparationError::InvalidAssociatedFloatSample);
                }
                data
            } else if associated_float {
                // A transform that cannot consume associated RGB needs real
                // straight coverage. Use the common loss-checked conversion.
                let domain = match decoded.color_contract.encoding {
                    DecodedRgbaEncoding::SourceLinearRgb => {
                        mondrian_effects::EffectColorDomain::SceneLinearRgb
                    }
                    _ => mondrian_effects::EffectColorDomain::LogPerceptualRgb { color_space },
                };
                let extent =
                    mondrian_effects::EffectFrameExtent::new(decoded.width, decoded.height);
                let format = mondrian_effects::EffectValueFormat::new(
                    mondrian_effects::EffectWorkingPrecision::Float32,
                    domain,
                    ColorFrameAlpha::PremultipliedFloat,
                );
                let copy = |samples: &[f32]| {
                    mondrian_effects::EffectFloatFrameView::new(
                        extent,
                        format,
                        sampling,
                        samples.as_chunks::<4>().0,
                    )
                    .to_owned()
                };
                // Weak reuse tokens do not own the samples. Transfer the last
                // strong owner's raster for in-place conversion when possible.
                let associated = match Arc::try_unwrap(data) {
                    Ok(samples) => match bytemuck::allocation::try_cast_vec(samples) {
                        Ok(pixels) => mondrian_effects::EffectFloatFrame::from_pixels(
                            extent, format, sampling, pixels,
                        ),
                        Err((_, samples)) => copy(&samples),
                    },
                    Err(shared) => copy(&shared),
                }?;
                let straight = mondrian_effects::materialize_straight_coverage(
                    associated,
                    mondrian_effects::EffectAlphaConsumer::ColorDomainTransition,
                )?;
                Arc::new(straight.into_parts().3.into_flattened())
            } else {
                data
            };
            match decoded.color_contract.encoding {
                DecodedRgbaEncoding::SourceEncodedRgb => {
                    let data =
                        Arc::try_unwrap(data).unwrap_or_else(|shared| shared.as_ref().clone());
                    CpuSourceColorFrame::from(CpuEncodedFloatColorFrame::source_flat_rgba_f32(
                        decoded.width,
                        decoded.height,
                        color_space,
                        data,
                    ))
                }
                DecodedRgbaEncoding::SourceLinearRgb => {
                    if !color_space.is_scene_linear() {
                        return Err(
                            SourceFramePreparationError::NonLinearIdentityMarkedSourceLinear {
                                color_space,
                            },
                        );
                    }
                    let linear = LinearFloatSource::new_shared(
                        decoded.width,
                        decoded.height,
                        color_space,
                        data,
                    );
                    CpuSourceColorFrame::from(if keep_associated {
                        linear.with_associated_alpha()
                    } else {
                        linear
                    })
                }
                DecodedRgbaEncoding::DataTexture => {
                    return Err(SourceFramePreparationError::DataTextureEnteredColorTransform);
                }
            }
        }
    };
    let source = if associated_float {
        source
    } else {
        source.normalize_alpha(alpha_interpretation)?
    };
    Ok(PreparedSourceFrame::ColorManaged { source: Arc::new(source), transform, sampling })
}

fn prepare_data_texture_frame(
    decoded: DecodedCpuSourceFrame,
    expected_components: usize,
    alpha_interpretation: AlphaInterpretation,
    working_color_space: WorkingColorSpace,
    sampling: mondrian_core::ImageSampling,
) -> Result<CpuColorFrame, SourceFramePreparationError> {
    let data = match decoded.pixels {
        DecodedCpuSourcePixels::Rgba8(shared) => {
            validate_component_count(
                decoded.width,
                decoded.height,
                expected_components,
                shared.len(),
            )?;
            let mut rgba = Arc::try_unwrap(shared).unwrap_or_else(|data| data.as_ref().clone());
            normalize_rgba8_alpha(&mut rgba, alpha_interpretation);
            rgba.chunks_exact(4)
                .map(|pixel| {
                    [
                        f32::from(pixel[0]) / 255.0,
                        f32::from(pixel[1]) / 255.0,
                        f32::from(pixel[2]) / 255.0,
                        f32::from(pixel[3]) / 255.0,
                    ]
                })
                .collect()
        }
        DecodedCpuSourcePixels::Rgba16(shared) => {
            validate_component_count(
                decoded.width,
                decoded.height,
                expected_components,
                shared.len(),
            )?;
            let mut rgba = shared
                .iter()
                .map(|sample| f32::from(*sample) / f32::from(u16::MAX))
                .collect::<Vec<_>>();
            normalize_rgba_f32_alpha(&mut rgba, alpha_interpretation)?;
            into_rgba_f32_pixels(rgba)
        }
        DecodedCpuSourcePixels::RgbaF32(shared) => {
            validate_component_count(
                decoded.width,
                decoded.height,
                expected_components,
                shared.len(),
            )?;
            let mut rgba = Arc::try_unwrap(shared).unwrap_or_else(|data| data.as_ref().clone());
            normalize_rgba_f32_alpha(&mut rgba, alpha_interpretation)?;
            into_rgba_f32_pixels(rgba)
        }
    };
    Ok(CpuColorFrame::working(WorkingRgbaF32Frame {
        sampling,
        alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
        width: decoded.width,
        height: decoded.height,
        data,
        color_space: working_color_space,
    }))
}

fn expected_rgba_components(width: u32, height: u32) -> Result<usize, SourceFramePreparationError> {
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(SourceFramePreparationError::ComponentCountOverflow { width, height })
}

fn validate_component_count(
    width: u32,
    height: u32,
    expected: usize,
    actual: usize,
) -> Result<(), SourceFramePreparationError> {
    if actual == expected {
        Ok(())
    } else {
        Err(SourceFramePreparationError::ComponentCountMismatch { width, height, expected, actual })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::types::{ColorEngine, WorkingColorSpace};
    use mondrian_media::{
        DecodedRgbaAlphaMode, DecodedVideoMatrix, DecodedVideoRange, DecodedVideoRangeContract,
        PreviewSourceColorContract,
    };

    fn decoded_float(
        color_space: ColorSpace,
        encoding: DecodedRgbaEncoding,
        samples: Vec<f32>,
    ) -> DecodedCpuSourceFrame {
        DecodedCpuSourceFrame {
            width: 1,
            height: 1,
            color_contract: DecodedRgbaFrameContract {
                source: PreviewSourceColorContract::new(
                    color_space,
                    DecodedVideoRangeContract::OverrideFull,
                ),
                encoding,
                alpha_mode: DecodedRgbaAlphaMode::Straight,
                applied_matrix: DecodedVideoMatrix::Rgb,
                applied_range: DecodedVideoRange::Full,
            },
            pixels: DecodedCpuSourcePixels::RgbaF32(Arc::new(samples)),
        }
    }

    #[test]
    fn source_reuse_requires_the_same_immutable_payload_and_decode_contract() {
        let fixture = || {
            decoded_float(
                ColorSpace::Srgb,
                DecodedRgbaEncoding::SourceEncodedRgb,
                vec![0.25, 0.5, 0.75, 1.0],
            )
        };
        let original = fixture();
        let token = original.reuse_token();
        assert_eq!(token, original.clone().reuse_token());
        assert_ne!(token, fixture().reuse_token());

        let mut different_contract = original.clone();
        different_contract.color_contract.applied_range = DecodedVideoRange::Limited;
        assert_ne!(token, different_contract.reuse_token());

        let mut different_geometry = original.clone();
        different_geometry.width += 1;
        assert_ne!(token, different_geometry.reuse_token());
    }

    fn decoded_data_rgba8(samples: Vec<u8>) -> DecodedCpuSourceFrame {
        DecodedCpuSourceFrame {
            width: 1,
            height: 1,
            color_contract: DecodedRgbaFrameContract {
                source: PreviewSourceColorContract::data_texture(
                    DecodedVideoRangeContract::OverrideFull,
                ),
                encoding: DecodedRgbaEncoding::DataTexture,
                alpha_mode: DecodedRgbaAlphaMode::Straight,
                applied_matrix: DecodedVideoMatrix::Rgb,
                applied_range: DecodedVideoRange::Full,
            },
            pixels: DecodedCpuSourcePixels::Rgba8(Arc::new(samples)),
        }
    }

    fn input_transform() -> RenderInputTransform {
        RenderInputTransform::to_working(
            WorkingColorSpace::LinearRec2020,
            false,
            ColorEngine::mondrian_standard(),
        )
    }

    #[test]
    fn decoded_associated_alpha_survives_proven_working_conversion_and_author_overrides() {
        mondrian_core::ocio::ensure_mondrian_default_ocio_loaded().expect("stock OCIO");
        let pixel = [2.0, -0.25, 0.125, 0.0];
        let mut decoded = decoded_float(
            ColorSpace::LinearRec709,
            DecodedRgbaEncoding::SourceLinearRgb,
            pixel.to_vec(),
        );
        let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
        let intent = input_transform();
        let mut session = RenderCpuColorExecutionSession::default();
        let mut output_rgb = None;
        for (reported, interpretation, expected_alpha, expected_coverage) in [
            (
                DecodedRgbaAlphaMode::Premultiplied,
                AlphaInterpretation::Auto,
                ColorFrameAlpha::PremultipliedFloat,
                0.0,
            ),
            (
                DecodedRgbaAlphaMode::Straight,
                AlphaInterpretation::Premultiplied,
                ColorFrameAlpha::PremultipliedFloat,
                0.0,
            ),
            (
                DecodedRgbaAlphaMode::Premultiplied,
                AlphaInterpretation::Straight,
                ColorFrameAlpha::StraightCoverage,
                0.0,
            ),
            (
                DecodedRgbaAlphaMode::Premultiplied,
                AlphaInterpretation::Ignore,
                ColorFrameAlpha::Opaque,
                1.0,
            ),
            (
                DecodedRgbaAlphaMode::Straight,
                AlphaInterpretation::Auto,
                ColorFrameAlpha::StraightCoverage,
                0.0,
            ),
        ] {
            decoded.color_contract.alpha_mode = reported;
            let prepared = prepare_decoded_cpu_source_frame(
                decoded.clone(),
                interpretation,
                intent.clone(),
                sampling,
            )
            .expect("valid decoded Float RGBA");
            let output = prepared.execute_cpu_with_session(&mut session).unwrap().frame;
            assert_eq!(output.descriptor().alpha, expected_alpha);
            assert_eq!(output.rgba_f32().data[0][3], expected_coverage);
            let rgb = &output.rgba_f32().data[0][..3];
            assert!(rgb.iter().any(|&channel| channel > 1.0));
            assert_ne!(rgb, &pixel[..3], "use a distinct working gamut");
            if let Some(expected) = &output_rgb {
                assert_eq!(rgb, expected);
            } else {
                output_rgb = Some(rgb.to_vec());
            }
        }
    }

    #[test]
    fn decoded_associated_alpha_refuses_loss_before_nonlinear_source_conversion() {
        let mut decoded = decoded_float(
            ColorSpace::Srgb,
            DecodedRgbaEncoding::SourceEncodedRgb,
            vec![2.0, -0.25, 0.125, 0.0],
        );
        decoded.color_contract.alpha_mode = DecodedRgbaAlphaMode::Premultiplied;
        let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
        let error = prepare_decoded_cpu_source_frame(
            decoded.clone(),
            AlphaInterpretation::Auto,
            input_transform(),
            sampling,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            SourceFramePreparationError::AssociatedAlphaConversion(_)
        ));

        let pixel = [0.25, 0.5, 0.75, 0.5];
        for (shared, spare) in [(true, 0), (false, 1), (false, 0)] {
            let mut samples = vec![0.0; pixel.len() + spare].into_boxed_slice().into_vec();
            samples.truncate(pixel.len());
            samples.copy_from_slice(&pixel);
            let original = samples.as_ptr();
            let data = Arc::new(samples);
            let retained = shared.then(|| Arc::clone(&data));
            let mut frame = decoded.clone();
            frame.pixels = DecodedCpuSourcePixels::RgbaF32(data);
            let _token = frame.reuse_token();
            let prepared = prepare_decoded_cpu_source_frame(
                frame,
                AlphaInterpretation::Auto,
                input_transform(),
                sampling,
            )
            .expect("positive coverage has a straight representation");
            let Some(CpuSourceColorFrame::EncodedFloat(source)) = prepared.color_managed_source()
            else {
                panic!("expected the original encoded Float route");
            };
            assert_eq!(source.descriptor().alpha, ColorFrameAlpha::StraightCoverage);
            assert_eq!(source.rgba_f32().data, [[0.5, 1.0, 1.5, 0.5]]);
            if let Some(retained) = retained {
                assert_eq!(retained.as_slice(), pixel);
            } else if spare == 0 {
                assert_eq!(source.rgba_f32().data.as_flattened().as_ptr(), original);
            }
        }
    }

    #[test]
    fn encoded_and_linear_float_classification_is_owned_by_preparation() {
        let encoded = prepare_decoded_cpu_source_frame(
            decoded_float(
                ColorSpace::Rec2100Pq,
                DecodedRgbaEncoding::SourceEncodedRgb,
                vec![0.25, 0.5, 0.75, 1.0],
            ),
            AlphaInterpretation::Straight,
            input_transform(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect("encoded float source");
        assert!(matches!(
            encoded.color_managed_source().expect("color-managed source"),
            CpuSourceColorFrame::EncodedFloat(_)
        ));

        let linear = prepare_decoded_cpu_source_frame(
            decoded_float(
                ColorSpace::LinearRec2020,
                DecodedRgbaEncoding::SourceLinearRgb,
                vec![-0.25, 0.5, 2.0, 1.0],
            ),
            AlphaInterpretation::Straight,
            input_transform(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect("linear float source");
        let CpuSourceColorFrame::LinearFloat(linear) =
            linear.color_managed_source().expect("color-managed source")
        else {
            panic!("source-linear decode must remain linear float");
        };
        assert_eq!(linear.data(), &[-0.25, 0.5, 2.0, 1.0]);
    }

    #[test]
    fn author_association_normalizes_coverage_for_nonlinear_input_color() {
        let prepared = prepare_decoded_cpu_source_frame(
            decoded_float(
                ColorSpace::Srgb,
                DecodedRgbaEncoding::SourceEncodedRgb,
                vec![0.125, 0.25, 0.5, 0.5],
            ),
            AlphaInterpretation::Premultiplied,
            input_transform(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect("premultiplied linear source");
        let CpuSourceColorFrame::EncodedFloat(encoded) =
            prepared.color_managed_source().expect("color-managed source")
        else {
            panic!("encoded source");
        };
        assert_eq!(encoded.rgba_f32().data, [[0.25, 0.5, 1.0, 0.5]]);
    }

    #[test]
    fn preparation_keeps_proven_linear_association_and_normalizes_for_nonlinear_execution() {
        mondrian_core::ocio::ensure_mondrian_default_ocio_loaded().expect("stock OCIO");
        let prepared = prepare_decoded_cpu_source_frame(
            decoded_float(
                ColorSpace::LinearRec2020,
                DecodedRgbaEncoding::SourceLinearRgb,
                vec![0.125, 0.25, 0.5, 0.5],
            ),
            AlphaInterpretation::Premultiplied,
            input_transform(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect("premultiplied source normalization");
        let CpuSourceColorFrame::LinearFloat(linear) =
            prepared.color_managed_source().expect("color-managed source")
        else {
            panic!("linear source");
        };
        assert_eq!(
            linear.descriptor().alpha,
            ColorFrameAlpha::PremultipliedFloat
        );
        assert_eq!(linear.data(), &[0.125, 0.25, 0.5, 0.5]);
        let converted = prepared
            .execute_cpu_with_session(&mut RenderCpuColorExecutionSession::default())
            .unwrap()
            .frame;
        assert_eq!(
            converted.descriptor().alpha,
            ColorFrameAlpha::PremultipliedFloat
        );
        assert_eq!(converted.rgba_f32().data, [[0.125, 0.25, 0.5, 0.5]]);

        // A non-linear source transform cannot commute with association.
        // The same samples must be straight before executing that transform.
        let prepared = prepare_decoded_cpu_source_frame(
            decoded_float(
                ColorSpace::Rec2100Hlg,
                DecodedRgbaEncoding::SourceEncodedRgb,
                vec![0.125, 0.25, 0.5, 0.5],
            ),
            AlphaInterpretation::Premultiplied,
            input_transform(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect("straight normalization before HLG decoding");
        let Some(CpuSourceColorFrame::EncodedFloat(encoded)) = prepared.color_managed_source()
        else {
            panic!("expected the encoded float source");
        };
        assert_eq!(
            encoded.descriptor().alpha,
            ColorFrameAlpha::StraightCoverage
        );
        assert_eq!(encoded.rgba_f32().data, [[0.25, 0.5, 1.0, 0.5]]);
    }

    #[test]
    fn prepared_encoded_source_executes_the_bound_input_transform() {
        let prepared = prepare_decoded_cpu_source_frame(
            decoded_float(
                ColorSpace::Rec2100Hlg,
                DecodedRgbaEncoding::SourceEncodedRgb,
                vec![0.25, 0.5, 0.75, 1.0],
            ),
            AlphaInterpretation::Straight,
            input_transform(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect("encoded source preparation");
        let mut session = RenderCpuColorExecutionSession::new(2);
        let execution = prepared
            .execute_cpu_with_session(&mut session)
            .expect("source-to-working execution");
        assert_eq!(
            execution.frame.rgba_f32().color_space,
            WorkingColorSpace::LinearRec2020
        );
    }

    #[test]
    fn bound_sampling_survives_shared_source_pixels_and_color_session_reuse() {
        mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
        let raw = Arc::new([17, 64, 255, 128].repeat(6));
        let source = CpuSourceColorFrame::from(CpuEncodedColorFrame::source_rgba8_shared(
            3,
            2,
            ColorSpace::Rec709,
            Arc::clone(&raw),
        ));
        let a = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(2, 1).unwrap(),
            [
                mondrian_core::Rational::new(1, 2),
                mondrian_core::Rational::new(3, 4),
            ],
        )
        .unwrap();
        let b = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(4, 3).unwrap(),
            [
                mondrian_core::Rational::new(2, 3),
                mondrian_core::Rational::new(1, 3),
            ],
        )
        .unwrap();
        let first = PreparedSourceFrame::from_typed_source(source.clone(), input_transform(), a);
        let second = PreparedSourceFrame::from_typed_source(source, input_transform(), b);
        assert!(
            Arc::strong_count(&raw) >= 3,
            "both interpretations retain the same raw samples"
        );
        let mut session = RenderCpuColorExecutionSession::new(2);
        let mut expected_pixels = None;
        for (prepared, sampling) in [(&first, a), (&second, b), (&first, a)] {
            let output = prepared.execute_cpu_with_session(&mut session).unwrap();
            assert_eq!(output.frame.rgba_f32().sampling, sampling);
            if let Some(expected) = &expected_pixels {
                assert_eq!(&output.frame.rgba_f32().data, expected);
            } else {
                expected_pixels = Some(output.frame.rgba_f32().data.clone());
            }
            let converted = crate::CpuColorTransformExecutor::working_to_working_with_session(
                &output.frame,
                WorkingColorSpace::LinearRec709,
                &ColorEngine::mondrian_standard(),
                &mut session,
            )
            .unwrap();
            assert_eq!(converted.frame.rgba_f32().sampling, sampling);
            let extent = mondrian_effects::EffectFrameExtent::new(3, 2);
            let format = mondrian_effects::EffectValueFormat::new(
                mondrian_effects::EffectWorkingPrecision::Float32,
                mondrian_effects::EffectColorDomain::SceneLinearRgb,
                converted.frame.rgba_f32().alpha,
            );
            let associated = mondrian_effects::EffectFloatFrame::from_pixels(
                extent,
                format,
                sampling,
                converted.frame.rgba_f32().data.clone(),
            )
            .unwrap()
            .into_alpha(mondrian_core::ColorFrameAlpha::PremultipliedFloat)
            .unwrap();
            assert_eq!(associated.sampling(), sampling);
            let straight = mondrian_effects::materialize_straight_coverage(
                associated,
                mondrian_effects::EffectAlphaConsumer::StraightCoverageOperation,
            )
            .unwrap();
            assert_eq!(straight.sampling(), sampling);
            let (_, _, sampling, pixels) = straight.into_parts();
            let restored = CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
                width: 3,
                height: 2,
                sampling,
                data: pixels,
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                color_space: WorkingColorSpace::LinearRec709,
            });
            use mondrian_effects::{EffectNodeExt, EffectType};
            let mut exposure =
                mondrian_effects::EffectNode::with_defaults(EffectType::BasicCorrection);
            exposure
                .set_static_value_by_parameter(
                    &EffectType::BasicCorrection.parameter_id("master_exposure").unwrap(),
                    mondrian_core::automation::PropertyValue::Float(1.0),
                )
                .unwrap();
            let graph = mondrian_effects::PreparedEffectProgram::prepare(
                &[exposure],
                &[],
                WorkingColorSpace::LinearRec709,
            )
            .unwrap()
            .evaluate(mondrian_core::TimelineTime::ZERO)
            .unwrap();
            let mut effects = mondrian_effects::EffectExecutionSession::default();
            let expected = effects
                .apply_compiled_rgba_f32(
                    mondrian_effects::EffectFloatFrameView::new(
                        extent,
                        format,
                        sampling,
                        &restored.rgba_f32().data,
                    ),
                    &graph,
                    0,
                    &mut mondrian_effects::EffectProcessorControl::uncancelled(),
                )
                .unwrap();
            assert_eq!(expected.sampling(), sampling);
            assert!(expected.pixels()[0][0] > restored.rgba_f32().data[0][0]);
            let target_sampling = mondrian_core::ImageSampling::from_full_raster(
                mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
                mondrian_core::Resolution { width: 10, height: 8 },
                mondrian_core::Resolution { width: 5, height: 4 },
            )
            .unwrap();
            let elements = [crate::TimelineCompositeElement::Media(
                crate::TimelineMediaLayer {
                    frame: &restored,
                    opacity: 1.0,
                    blend_mode: mondrian_core::BlendMode::Normal,
                    transform: [1.0, 0.0, 1.0, 0.0, 1.0, 1.0],
                    effect_graph: graph,
                    frame_seed: 0,

                    processor_input_plan: None,
                },
            )];
            let engine = ColorEngine::mondrian_standard();
            let composite = crate::composite_timeline_elements_color_frame_with_diagnostics(
                5,
                4,
                &elements,
                crate::TimelineCompositeOptions::default(),
                crate::TimelineEffectColorRuntime::new(
                    &engine,
                    WorkingColorSpace::LinearRec709,
                    target_sampling,
                ),
                &mut crate::TimelineCompositeScratch::default(),
                &mut mondrian_effects::EffectProcessorControl::uncancelled(),
            )
            .unwrap();
            assert_eq!(composite.frame.rgba_f32().sampling, target_sampling);
            assert_eq!(restored.rgba_f32().sampling, sampling);
            assert_eq!(composite.execution.zero_copy_identity_passthroughs, 0);
            // Translation executes a spatial join; it does not relabel the source image.
            for y in 0..4_usize {
                for x in 0..5_usize {
                    let oracle = if (1..4).contains(&x) && (1..3).contains(&y) {
                        expected.pixels()[(y - 1) * 3 + x - 1]
                    } else {
                        [0.0; 4]
                    };
                    for (actual, expected) in
                        composite.frame.rgba_f32().data[y * 5 + x].iter().zip(oracle)
                    {
                        assert!((*actual - expected).abs() < 1.0e-6, "pixel ({x}, {y})");
                    }
                }
            }
        }
        assert_eq!(&*raw, &[17, 64, 255, 128].repeat(6));
        let numeric = prepare_decoded_cpu_source_frame(
            decoded_data_rgba8(vec![17, 64, 255, 128]),
            AlphaInterpretation::Straight,
            SourceFramePreparationIntent::data_texture(WorkingColorSpace::LinearRec2020),
            b,
        )
        .unwrap();
        assert_eq!(numeric.data_texture_frame().unwrap().rgba_f32().sampling, b);
        assert_eq!(
            numeric
                .execute_cpu_with_session(&mut session)
                .unwrap()
                .frame
                .rgba_f32()
                .sampling,
            b
        );
    }

    #[test]
    fn preparation_rejects_inconsistent_linear_identity_and_payload_extent() {
        let inconsistent = prepare_decoded_cpu_source_frame(
            decoded_float(
                ColorSpace::Rec2100Pq,
                DecodedRgbaEncoding::SourceLinearRgb,
                vec![0.25, 0.5, 0.75, 1.0],
            ),
            AlphaInterpretation::Straight,
            input_transform(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect_err("non-linear identity cannot claim source-linear samples");
        assert_eq!(
            inconsistent,
            SourceFramePreparationError::NonLinearIdentityMarkedSourceLinear {
                color_space: ColorSpace::Rec2100Pq,
            }
        );

        let malformed = prepare_decoded_cpu_source_frame(
            decoded_float(
                ColorSpace::Rec709,
                DecodedRgbaEncoding::SourceEncodedRgb,
                vec![0.0; 3],
            ),
            AlphaInterpretation::Straight,
            input_transform(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect_err("malformed component count");
        assert_eq!(
            malformed,
            SourceFramePreparationError::ComponentCountMismatch {
                width: 1,
                height: 1,
                expected: 4,
                actual: 3,
            }
        );
    }

    #[test]
    fn decoded_float_storage_uses_initialized_components_only() {
        let pixel = [f32::from_bits(1), -0.0, 4.5, 0.5];
        for spare in 0..=4 {
            for numeric in [false, true] {
                let mut samples = vec![0.0; pixel.len() + spare].into_boxed_slice().into_vec();
                samples.truncate(pixel.len());
                samples.copy_from_slice(&pixel);
                let original = samples.as_ptr();
                let mut decoded = decoded_float(
                    ColorSpace::Rec709,
                    DecodedRgbaEncoding::SourceEncodedRgb,
                    samples,
                );
                let intent = if numeric {
                    decoded.color_contract.source = PreviewSourceColorContract::data_texture(
                        DecodedVideoRangeContract::OverrideFull,
                    );
                    decoded.color_contract.encoding = DecodedRgbaEncoding::DataTexture;
                    SourceFramePreparationIntent::data_texture(WorkingColorSpace::LinearRec2020)
                } else {
                    input_transform().into()
                };
                let prepared = prepare_decoded_cpu_source_frame(
                    decoded,
                    AlphaInterpretation::Straight,
                    intent,
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                )
                .unwrap();
                let pixels = match (&prepared, prepared.color_managed_source()) {
                    (PreparedSourceFrame::DataTexture { frame, .. }, None) if numeric => {
                        &frame.rgba_f32().data
                    }
                    (_, Some(CpuSourceColorFrame::EncodedFloat(frame))) if !numeric => {
                        &frame.rgba_f32().data
                    }
                    _ => panic!("unexpected float source route"),
                };
                assert_eq!(pixels.len(), 1);
                assert_eq!(pixels[0].map(f32::to_bits), pixel.map(f32::to_bits));
                if spare % pixel.len() == 0 {
                    assert_eq!(pixels.as_flattened().as_ptr(), original);
                }
            }
        }
    }

    #[test]
    fn data_texture_bypasses_ocio_and_preserves_normalized_numeric_channels() {
        let prepared = prepare_decoded_cpu_source_frame(
            decoded_data_rgba8(vec![17, 64, 255, 128]),
            AlphaInterpretation::Straight,
            SourceFramePreparationIntent::data_texture(WorkingColorSpace::LinearRec2020),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect("explicit data-texture preparation");

        assert!(prepared.is_data_texture());
        assert!(prepared.color_managed_source().is_none());
        assert!(prepared.color_managed_gpu_input().is_none());
        let mut session = RenderCpuColorExecutionSession::new(0);
        let execution = prepared
            .execute_cpu_with_session(&mut session)
            .expect("numeric bypass execution");
        assert_eq!(execution.color_diagnostics, None);
        assert_eq!(
            execution.stage_diagnostics,
            crate::RenderColorStageDiagnostics::default()
        );
        assert_eq!(
            execution.frame.rgba_f32().data,
            vec![[17.0 / 255.0, 64.0 / 255.0, 1.0, 128.0 / 255.0]]
        );
        assert_eq!(
            execution.frame.rgba_f32().color_space,
            WorkingColorSpace::LinearRec2020
        );
    }

    #[test]
    fn preparation_fails_closed_when_payload_and_intent_domains_disagree() {
        let data_into_color = prepare_decoded_cpu_source_frame(
            decoded_data_rgba8(vec![0, 64, 255, 255]),
            AlphaInterpretation::Straight,
            input_transform(),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect_err("data texture cannot enter OCIO");
        assert_eq!(
            data_into_color,
            SourceFramePreparationError::DataTextureEnteredColorTransform
        );

        let color_into_data = prepare_decoded_cpu_source_frame(
            decoded_float(
                ColorSpace::Rec709,
                DecodedRgbaEncoding::SourceEncodedRgb,
                vec![0.0, 0.25, 1.0, 1.0],
            ),
            AlphaInterpretation::Straight,
            SourceFramePreparationIntent::data_texture(WorkingColorSpace::LinearRec2020),
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect_err("color payload cannot enter numeric bypass");
        assert_eq!(
            color_into_data,
            SourceFramePreparationError::ColorPayloadEnteredDataTextureBypass
        );
    }
}
