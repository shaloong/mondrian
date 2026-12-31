//! Float32 Camera Lens Blur grade and raster materialization.

mod aperture;
mod depth;
mod sampling;

pub use depth::{depth_blur_frame_f32, DepthBlurError, DepthBlurGrade, DepthBlurParameters};

use self::aperture::{blur_radius, Aperture, ApertureError, ApertureTap, FOCUS_EPSILON};
use self::sampling::{ApertureSampling, HighlightControls};
use crate::rgba_mips::{level_count, peak_bytes, MipEdge, RgbaMipPyramid};
use crate::{
    sample_auxiliary_f32, AuxiliaryCoordinateMapping, AuxiliaryFilter, AuxiliaryFloatFrame,
    AuxiliaryOutOfBounds, AuxiliarySampling, EffectFloatFrameError, EffectFloatFrameView,
    EffectFrameExtent, EffectRasterBounds, PIXEL_CENTRE,
};
use mondrian_core::ImageSampling;
use std::hash::{Hash, Hasher};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum LensMapChannel {
    Luminance,
    Red,
    Green,
    Blue,
    Alpha,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LensMapPlacement {
    CenterMap,
    StretchToFit,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraLensBlurParameters {
    pub radius: f32,
    pub blades: u8,
    pub roundness: f32,
    pub aspect: f32,
    pub rotation: f32,
    pub fringe: f32,
    pub focus: f32,
    pub map_channel: LensMapChannel,
    pub map_placement: LensMapPlacement,
    pub invert: bool,
    pub repeat_edges: bool,
    pub linear: bool,
    pub gain: f32,
    pub threshold: f32,
    pub saturation: f32,
    pub luminance: [f32; 3],
}

impl Default for CameraLensBlurParameters {
    fn default() -> Self {
        Self {
            radius: 5.0,
            blades: 6,
            roundness: 0.0,
            aspect: 1.0,
            rotation: 0.0,
            fringe: 100.0,
            focus: 0.0,
            map_channel: LensMapChannel::Luminance,
            map_placement: LensMapPlacement::CenterMap,
            invert: false,
            repeat_edges: true,
            linear: false,
            gain: 0.0,
            threshold: 0.8,
            saturation: 0.0,
            luminance: mondrian_core::WorkingColorSpace::LinearRec709.luminance_coefficients(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraLensBlurGrade {
    parameters: CameraLensBlurParameters,
    aperture: Aperture,
    depth: Option<depth::DepthResponse>,
}

/// Exact delivery geometry used by both raster executors to sample focus.
#[derive(Debug, Clone, Copy)]
pub struct LensFocusMapGrid {
    pub extent: EffectFrameExtent,
    pub sampling: ImageSampling,
    pub transform: [f32; 6],
    pub policy: AuxiliarySampling,
}

/// Packed layout for the aperture shader.
pub struct CameraLensBlurGpuControls {
    pub cells: [[u32; 4]; 8],
    pub taps: Vec<[u32; 4]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CameraLensBlurError {
    #[error("Camera Lens Blur iris control is invalid: {0:?}")]
    Aperture(ApertureError),
    #[error("Camera Lens Blur radius, focus, or highlight controls are out of range")]
    Range,
}

impl CameraLensBlurGrade {
    /// Validate lens, aperture and depth controls as a single renderable grade.
    pub fn new(parameters: CameraLensBlurParameters) -> Result<Self, CameraLensBlurError> {
        let p = parameters;
        if !(0.0..=500.0).contains(&p.radius)
            || ![p.focus, p.gain, p.threshold, p.saturation]
                .into_iter()
                .all(|value| (0.0..=1.0).contains(&value))
            || !p.luminance.into_iter().all(f32::is_finite)
        {
            return Err(CameraLensBlurError::Range);
        }
        let aperture = Aperture::new(p.blades, p.roundness, p.aspect, p.rotation, p.fringe)
            .map_err(CameraLensBlurError::Aperture)?;
        Ok(Self { parameters, aperture, depth: None })
    }

    /// Whether the lens operation can leave every source sample unchanged.
    pub fn is_identity(self) -> bool {
        self.parameters.radius == 0.0
    }

    pub(crate) fn hash_state(self, state: &mut impl Hasher) {
        let p = self.parameters;
        (
            p.blades,
            p.map_channel,
            p.map_placement,
            p.invert,
            p.repeat_edges,
            p.linear,
        )
            .hash(state);
        [
            p.radius,
            p.roundness,
            p.aspect,
            p.rotation,
            p.fringe,
            p.focus,
            p.gain,
            p.threshold,
            p.saturation,
        ]
        .into_iter()
        .chain(p.luminance)
        .for_each(|value| value.to_bits().hash(state));
        // The original lens profile must keep its exact persisted signature.
        if let Some(d) = self.depth {
            d.axes.map(f32::to_bits).hash(state);
            d.slope.to_bits().hash(state);
            d.half_width.to_bits().hash(state);
            d.filter.identity_code().hash(state);
            if let Some(focus) = d.source_focus {
                SOURCE_Z_CHANNEL.hash(state);
                focus.to_bits().hash(state);
            }
        }
    }

    /// Estimate peak scratch bytes for the mip pyramid and aperture tap storage.
    pub fn scratch_bytes(self, extent: EffectFrameExtent) -> usize {
        peak_bytes(extent, self.mip_levels(extent))
            .saturating_add(120 * std::mem::size_of::<ApertureTap>())
    }

    /// Number of resolution levels used for lens sampling.
    pub fn mip_levels(self, extent: EffectFrameExtent) -> u32 {
        // Coarser 2D levels would mix pixels across a disabled blur axis.
        if self.depth.is_some_and(|d| d.axes.contains(&0.)) {
            1
        } else {
            level_count(extent)
        }
    }

    /// Number of RGBA texels across all sampled pyramid levels.
    pub fn pyramid_pixel_count(self, extent: EffectFrameExtent) -> u64 {
        crate::rgba_mips::pixel_count(extent, self.mip_levels(extent))
    }

    /// Pack lens and depth sampling controls for the actual raster.
    pub fn gpu_controls(
        self,
        source: EffectFrameExtent,
        stage: EffectRasterBounds,
        sampling: ImageSampling,
        map: Option<LensFocusMapGrid>,
    ) -> CameraLensBlurGpuControls {
        let p = self.parameters;
        let (aperture, taps) = self.prepare(sampling);
        let [body, rim] = sampling::footprint_scales(&taps);
        let [a, b, x, c, d, y] = map.map_or([0.0; 6], |map| {
            lens_stage_to_map(source, stage, sampling, map, p.map_placement)
        });
        let nearest = map.is_some_and(|map| map.policy.filter == AuxiliaryFilter::Nearest);
        let float_cells = [
            [p.gain, p.threshold, p.saturation, u8::from(p.linear) as f32],
            [
                p.luminance[0],
                p.luminance[1],
                p.luminance[2],
                self.depth.map_or(0., |d| d.slope),
            ],
            [
                p.radius,
                self.depth.and_then(|d| d.source_focus).unwrap_or(p.focus),
                self.depth.map_or(u8::from(p.invert) as f32, |d| d.half_width),
                u8::from(map.is_some()) as f32,
            ],
            [
                aperture.pixels_per_unit[0],
                aperture.pixels_per_unit[1],
                aperture.major_step[0],
                aperture.major_step[1],
            ],
            [aperture.major_length, aperture.minor_length, body, rim],
            [a, b, x, u8::from(nearest) as f32],
            [c, d, y, FOCUS_EPSILON],
        ];
        let mut cells = [[0; 4]; 8];
        for (cell, value) in cells.iter_mut().zip(float_cells) {
            *cell = value.map(f32::to_bits);
        }
        cells[7] = [
            if self.uses_source_z() {
                SOURCE_Z_CHANNEL
            } else {
                p.map_channel as u32
            },
            u32::from(p.repeat_edges),
            u32::from(
                map.is_some_and(|map| map.policy.out_of_bounds == AuxiliaryOutOfBounds::Clamp),
            ),
            taps.len() as u32,
        ];
        let taps = taps
            .into_iter()
            .map(|tap| {
                [
                    tap.offset[0].to_bits(),
                    tap.offset[1].to_bits(),
                    tap.weight.to_bits(),
                    u32::from(tap.rim),
                ]
            })
            .collect();
        CameraLensBlurGpuControls { cells, taps }
    }

    /// Native camera data is unassociated and has no visual placement.
    #[must_use]
    pub fn uses_source_z(self) -> bool {
        self.depth.is_some_and(|d| d.source_focus.is_some())
    }

    /// Sampling policy for an independently supplied depth map.
    pub fn auxiliary_sampling(self) -> AuxiliarySampling {
        if self.uses_source_z() {
            return AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP;
        }
        let boundary = match self.parameters.map_placement {
            LensMapPlacement::CenterMap => AuxiliaryOutOfBounds::Transparent,
            LensMapPlacement::StretchToFit => AuxiliaryOutOfBounds::Clamp,
        };
        AuxiliarySampling::new(
            AuxiliaryCoordinateMapping::FrameTransform,
            self.depth.map_or(AuxiliaryFilter::Linear, |d| d.filter),
            boundary,
        )
    }

    fn highlights(self) -> HighlightControls {
        let p = self.parameters;
        HighlightControls {
            gain: p.gain,
            threshold: p.threshold,
            saturation: p.saturation,
            linear: p.linear,
            luminance: p.luminance,
        }
    }

    fn channel(self, sample: [f32; 4]) -> f32 {
        match self.parameters.map_channel {
            LensMapChannel::Luminance => {
                let [lr, lg, lb] = self.parameters.luminance;
                let [r, g, b, _] = sample;
                ((r * lr + g * lg) + b * lb).clamp(0.0, 1.0)
            }
            LensMapChannel::Red => sample[0],
            LensMapChannel::Green => sample[1],
            LensMapChannel::Blue => sample[2],
            LensMapChannel::Alpha => sample[3],
        }
    }

    fn prepare(self, sampling: ImageSampling) -> (ApertureSampling, Vec<ApertureTap>) {
        let p = self.parameters;
        let physical = physical_step(sampling);
        let sampling = match self.depth {
            Some(d) => d.sampling(physical),
            None => ApertureSampling::new(p.aspect, p.rotation, physical.map(f32::recip)),
        };
        (sampling, self.aperture.sample(sampling.quality(p.radius)))
    }
}

// The five existing visual channels occupy codes 0 through 4.
const SOURCE_Z_CHANNEL: u32 = 5;

pub(crate) fn execute_lens_blur_node(
    primary: crate::EffectFloatFrame,
    source_extent: EffectFrameExtent,
    auxiliary: Option<(AuxiliaryFloatFrame<'_>, AuxiliarySampling)>,
    grade: CameraLensBlurGrade,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<crate::EffectFloatFrame, crate::EffectFloatExecutionError> {
    use crate::EffectFloatExecutionError;
    if primary.is_empty() || grade.is_identity() {
        return Ok(primary);
    }
    let mut checkpoint = || {
        control
            .checkpoint()
            .map_err(|reason| EffectFloatExecutionError::Stopped { reason })
    };
    let mut primary = crate::materialize_finite_coverage_controlled(
        primary,
        crate::EffectAlphaConsumer::StraightCoverageOperation,
        &mut checkpoint,
    )?;
    let stage = EffectRasterBounds::centered_on(source_extent, primary.extent())
        .ok_or(EffectFloatFrameError::ExtentOverflow)?;
    *primary.allocation_mut() = lens_blur_pixels(
        primary.view(),
        source_extent,
        stage,
        auxiliary,
        grade,
        &mut checkpoint,
    )?;
    primary.set_format_after_write(
        primary.format().with_alpha(mondrian_core::ColorFrameAlpha::StraightCoverage),
    );
    primary.view().validate_controlled(&mut checkpoint)?;
    Ok(primary)
}

fn physical_step(sampling: ImageSampling) -> [f32; 2] {
    let par = sampling.sample_aspect_ratio().to_f64() as f32;
    let [x, y] = sampling.render_scale().map(|fraction| fraction.to_f64() as f32);
    [par / x, y.recip()]
}

/// Affine from actual stage pixel centers to the delivered map's normalized coordinates.
fn lens_stage_to_map(
    source: EffectFrameExtent,
    stage: EffectRasterBounds,
    primary_sampling: ImageSampling,
    map: LensFocusMapGrid,
    placement: LensMapPlacement,
) -> [f32; 6] {
    let base = [source.width().max(1) as f32, source.height().max(1) as f32];
    let offset = stage.origin_half_pixels().map(|p| p as f32 * 0.5);
    let transform = if map.policy.mapping == AuxiliaryCoordinateMapping::FrameTransform {
        map.transform
    } else {
        [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
    };
    let mut scale = [1.0; 2];
    if placement == LensMapPlacement::CenterMap {
        let map_extent = map.extent;
        let map_size = [
            map_extent.width().max(1) as f32,
            map_extent.height().max(1) as f32,
        ];
        let step = physical_step(primary_sampling);
        let map_step = physical_step(map.sampling);
        scale = std::array::from_fn(|i| (base[i] * step[i]) / (map_size[i] * map_step[i]));
    }
    let row = |axis: usize| {
        let k = axis * 3;
        let a = transform[k] * scale[axis] / base[0];
        let b = transform[k + 1] * scale[axis] / base[1];
        let translation = transform[k + 2] * scale[axis] + (1.0 - scale[axis]) * 0.5;
        [a, b, (a * offset[0] + b * offset[1]) + translation]
    };
    let [a, b, from_x] = row(0);
    let [c, d, from_y] = row(1);
    [a, b, from_x, c, d, from_y]
}

/// Render a complete straight-coverage, scene-linear Float32 frame.
pub fn camera_lens_blur_frame_f32(
    primary: EffectFloatFrameView<'_>,
    auxiliary: Option<AuxiliaryFloatFrame<'_>>,
    grade: CameraLensBlurGrade,
) -> Result<crate::EffectFloatFrame, EffectFloatFrameError> {
    let expected = crate::EffectValueFormat::new(
        crate::EffectWorkingPrecision::Float32,
        crate::EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightCoverage,
    );
    if primary.format() != expected {
        return Err(EffectFloatFrameError::FormatMismatch { expected, actual: primary.format() });
    }
    primary.validate()?;
    if let Some(map) = auxiliary {
        map.frame.validate()?;
    }
    let extent = primary.extent();
    let output = lens_blur_pixels(
        primary,
        extent,
        EffectRasterBounds::from_extent(extent),
        auxiliary.map(|map| (map, grade.auxiliary_sampling())),
        grade,
        &mut || Ok::<_, EffectFloatFrameError>(()),
    )?;
    crate::EffectFloatFrame::from_pixels(extent, expected, primary.sampling(), output)
}

pub(crate) fn lens_blur_pixels<E: From<EffectFloatFrameError>>(
    primary: EffectFloatFrameView<'_>,
    primary_extent: EffectFrameExtent,
    stage: EffectRasterBounds,
    auxiliary: Option<(AuxiliaryFloatFrame<'_>, AuxiliarySampling)>,
    grade: CameraLensBlurGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let extent = primary.extent();
    let [w, h] = [extent.width() as usize, extent.height() as usize];
    let expected = w.checked_mul(h).ok_or(EffectFloatFrameError::ExtentOverflow)?;
    let actual = primary.pixels().len();
    if actual != expected {
        return Err(EffectFloatFrameError::ExtentMismatch { expected, actual }.into());
    }
    let mut output = Vec::new();
    let required_bytes = expected.checked_mul(16).ok_or(EffectFloatFrameError::ExtentOverflow)?;
    output
        .try_reserve_exact(expected)
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable { required_bytes })?;
    if grade.is_identity() || extent.is_empty() {
        for span in primary.pixels().chunks(4096) {
            checkpoint()?;
            output.extend_from_slice(span);
        }
        return Ok(output);
    }
    let p = grade.parameters;
    let native = if grade.uses_source_z() {
        let (plane, policy) = auxiliary.ok_or(EffectFloatFrameError::InvalidNativeDepthGrid)?;
        if policy != grade.auxiliary_sampling()
            || plane.frame.format().alpha() != mondrian_core::ColorFrameAlpha::StraightCoverage
        {
            return Err(EffectFloatFrameError::InvalidNativeDepthGrid.into());
        }
        let region =
            crate::adjustment::EffectRasterRegion::full_frame(extent.width(), extent.height());
        Some(
            crate::data_plane::NativeGrid::new(actual, region, plane)
                .ok_or(EffectFloatFrameError::InvalidNativeDepthGrid)?,
        )
    } else {
        None
    };
    let transform = auxiliary.filter(|_| native.is_none()).map(|(map, sampling)| {
        lens_stage_to_map(
            primary_extent,
            stage,
            primary.sampling(),
            LensFocusMapGrid {
                extent: map.frame.extent(),
                sampling: map.frame.sampling(),
                transform: map.transform,
                policy: sampling,
            },
            p.map_placement,
        )
    });
    let highlights = grade.highlights();
    let (aperture, taps) = grade.prepare(primary.sampling());
    let scales = sampling::footprint_scales(&taps);
    let constant_footprints =
        auxiliary.is_none().then(|| aperture.footprints(p.radius, taps.len(), scales));
    let mips = RgbaMipPyramid::prepare(
        extent,
        grade.mip_levels(extent),
        |[x, y]| highlights.prepare(primary.pixels()[y * w + x]),
        checkpoint,
    )?;
    let edge = if p.repeat_edges {
        MipEdge::Clamp
    } else {
        MipEdge::Transparent
    };
    for (index, &pixel) in primary.pixels().iter().enumerate() {
        if index.is_multiple_of(64) {
            checkpoint()?;
        }
        let center = [
            (index % w) as f32 + PIXEL_CENTRE,
            (index / w) as f32 + PIXEL_CENTRE,
        ];
        let map = if let Some(grid) = native {
            grid.depth((index % w) as u32, (index / w) as u32)
        } else {
            auxiliary.zip(transform).map(|((map, mut sampling), t)| {
                sampling.mapping = AuxiliaryCoordinateMapping::PrimaryGrid;
                let [x, y] = center;
                let uv = [(t[0] * x + t[1] * y) + t[2], (t[3] * x + t[4] * y) + t[5]];
                grade.channel(sample_auxiliary_f32(map, uv, sampling))
            })
        };
        let radius = match grade.depth {
            Some(d) => map.map_or(0., |depth| d.radius(depth, p.focus, p.radius)),
            None => blur_radius(p.radius, map, p.focus, p.invert),
        };
        if radius == 0.0 {
            output.push(pixel);
            continue;
        }
        let footprints =
            constant_footprints.unwrap_or_else(|| aperture.footprints(radius, taps.len(), scales));
        let convolved = aperture.gather(center, radius, &taps, footprints, |[x, y], lod| {
            if grade.depth.is_some() && aperture.minor_length == 0. {
                mips.sample_base_pixels([x, y], edge)
            } else {
                mips.sample([x / w as f32, y / h as f32], lod, edge)
            }
        });
        output.push(highlights.finish(convolved));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    mod depth_blur;
    use crate::{
        AuxiliaryPolicy, AuxiliaryResolution, EffectColorDomain, EffectValueFormat,
        EffectWorkingPrecision,
    };
    use mondrian_core::{
        AssetId, ClipId, PropertyValue, SequenceId, TimelineTime, VisualSourceReference,
        VisualSourceRetime,
    };
    use mondrian_core::{ColorFrameAlpha, WorkingColorSpace};

    fn view(extent: EffectFrameExtent, pixels: &[[f32; 4]]) -> EffectFloatFrameView<'_> {
        EffectFloatFrameView::new(
            extent,
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            ImageSampling::UNIT_SQUARE,
            pixels,
        )
    }

    fn parameters() -> CameraLensBlurParameters {
        CameraLensBlurParameters {
            radius: 5.0,
            blades: 6,
            roundness: 0.0,
            aspect: 1.0,
            rotation: 0.0,
            fringe: 100.0,
            focus: 0.25,
            map_channel: LensMapChannel::Alpha,
            map_placement: LensMapPlacement::StretchToFit,
            invert: false,
            repeat_edges: true,
            linear: true,
            gain: 0.0,
            threshold: 0.8,
            saturation: 0.0,
            luminance: WorkingColorSpace::LinearRec709.luminance_coefficients(),
        }
    }

    #[test]
    fn camera_lens_blur_graph_binds_typed_focus_maps_and_elides_radius_zero() {
        use crate::{
            compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
            EffectGpuSpatialPass, EffectGpuStage, EffectType,
        };
        let kind = EffectType::CameraLensBlur;
        let retime = VisualSourceRetime {
            time_offset: TimelineTime::new(-1, 4).unwrap(),
            ..Default::default()
        };
        let asset = VisualSourceReference::Asset { asset_id: AssetId::new(), retime };
        let clip = VisualSourceReference::Clip { clip_id: ClipId::new(), retime };
        let sequence = VisualSourceReference::Sequence { sequence_id: SequenceId::new(), retime };
        for (reference, radius) in [
            (asset, 0.0),
            (asset, 5.0),
            (clip, 5.0),
            (sequence, 5.0),
            (VisualSourceReference::Unbound, 5.0),
        ] {
            let mut effect = instantiate_effect_node(kind.clone()).unwrap();
            assert_eq!(effect.properties.iter().count(), 16);
            for (name, value) in [
                ("blur_map", PropertyValue::VisualSource(reference)),
                ("radius", PropertyValue::Float(radius)),
            ] {
                effect
                    .set_static_value_by_parameter(&kind.parameter_id(name).unwrap(), value)
                    .unwrap();
            }
            let graph = compile_clip_effect_graph(
                &[effect],
                &[],
                TimelineTime::ZERO,
                WorkingColorSpace::LinearRec709,
            )
            .unwrap();
            let plan = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
            if radius == 0.0 {
                assert!(graph.auxiliary_inputs().is_empty());
                assert!(plan.stages().is_empty());
                continue;
            }
            let slot = if reference == VisualSourceReference::Unbound {
                assert!(graph.auxiliary_inputs().is_empty());
                None
            } else {
                let [input] = graph.auxiliary_inputs() else {
                    panic!("expected one focus map")
                };
                assert_eq!(input.role(), crate::AuxiliaryRole::Map);
                assert_eq!(
                    graph.auxiliary_source_binding(0).unwrap().reference(),
                    reference
                );
                Some(0)
            };
            assert!(plan.requires_image_sampling());
            assert!(matches!(plan.stages(), [EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::CameraLensBlur { external_slot, .. }, ..
            }] if *external_slot == slot));
        }
    }

    #[test]
    fn camera_lens_blur_missing_focus_map_has_strict_and_preview_paths() {
        use crate::{
            compile_clip_effect_graph, instantiate_effect_node, EffectFloatExecutionError,
            EffectType, PreparedEffectProgram,
        };
        let kind = EffectType::CameraLensBlur;
        let reference = VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: Default::default(),
        };
        let parameter = kind.parameter_id("blur_map").unwrap();
        let mut effect = instantiate_effect_node(kind).unwrap();
        effect
            .set_static_value_by_parameter(&parameter, PropertyValue::VisualSource(reference))
            .unwrap();
        let effects = [effect];
        let space = WorkingColorSpace::LinearRec709;
        let time = TimelineTime::ZERO;
        let strict = compile_clip_effect_graph(&effects, &[], time, space).unwrap();
        let pixels = [[0.4, 0.5, 0.6, 0.7]];
        let input = view(EffectFrameExtent::new(1, 1), &pixels);
        assert!(matches!(
            crate::apply_compiled_effect_graph_rgba_f32(input, &strict, 0),
            Err(EffectFloatExecutionError::AuxiliaryInput(
                crate::EffectExecutionError::AuxiliaryFrameMissing { slot: 0 }
            ))
        ));
        let preview = PreparedEffectProgram::prepare_for_auxiliary_preview(&effects, &[], space)
            .unwrap()
            .evaluate_auxiliary_preview(time, &[reference])
            .unwrap();
        let feedback = preview.auxiliary_preview_fallbacks().next().unwrap();
        assert_eq!(feedback.effect_id(), effects[0].id);
        assert_eq!(feedback.parameter_id(), &parameter);
        assert_eq!(feedback.reference(), reference);
        assert_eq!(
            crate::apply_compiled_effect_graph_rgba_f32(input, &preview, 0)
                .unwrap()
                .pixels(),
            pixels
        );
    }

    #[test]
    fn focal_map_preserves_an_entire_image_including_hidden_rgb() {
        let extent = EffectFrameExtent::new(5, 3);
        let primary = std::array::from_fn::<_, 15, _>(|i| [-0.4 + i as f32, 0.5, 1.1, 0.0]);
        for (channel, focus, invert, filter) in [
            (0.25, 0.25, false, AuxiliaryFilter::Linear),
            (0.8, 0.2, true, AuxiliaryFilter::Nearest),
        ] {
            let map = [[0.3, 0.7, 0.8, channel]];
            let map = AuxiliaryFloatFrame::new(
                view(EffectFrameExtent::new(1, 1), &map),
                AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
            );
            let grade = CameraLensBlurGrade::new(CameraLensBlurParameters {
                focus,
                invert,
                ..parameters()
            })
            .unwrap();
            let sampling = AuxiliarySampling { filter, ..grade.auxiliary_sampling() };
            let output = lens_blur_pixels(
                view(extent, &primary),
                extent,
                EffectRasterBounds::from_extent(extent),
                Some((map, sampling)),
                grade,
                &mut || Ok::<_, EffectFloatFrameError>(()),
            )
            .unwrap();
            assert_eq!(output, primary);
        }
    }

    #[test]
    fn unbound_map_uses_full_radius_and_outside_taps_change_coverage() {
        let extent = EffectFrameExtent::new(7, 5);
        let pixels = [[2.0, -0.12, 0.8, 0.5]; 35];
        let p = parameters();
        let render = |grade| {
            lens_blur_pixels(
                view(extent, &pixels),
                extent,
                EffectRasterBounds::from_extent(extent),
                None,
                grade,
                &mut || Ok::<_, EffectFloatFrameError>(()),
            )
            .unwrap()
        };
        let repeat = render(CameraLensBlurGrade::new(p).unwrap());
        let transparent = render(
            CameraLensBlurGrade::new(CameraLensBlurParameters { repeat_edges: false, ..p })
                .unwrap(),
        );
        assert!((repeat[0][3] - 0.5).abs() < 1.0e-6);
        assert!(transparent[0][3] > 0.0 && transparent[0][3] < 0.25);
        assert!((transparent[0][0] - 2.0).abs() < 1.0e-6);
    }

    #[test]
    fn a_large_stretched_aperture_retains_energy_from_a_narrow_opaque_line() {
        let extent = EffectFrameExtent::new(67, 51);
        let pixels = (0..67 * 51)
            .map(|index| {
                if index % 67 == 33 {
                    [4.0, 2.0, 1.0, 1.0]
                } else {
                    [0.0; 4]
                }
            })
            .collect::<Vec<_>>();
        let grade = CameraLensBlurGrade::new(CameraLensBlurParameters {
            radius: 500.0,
            aspect: 100.0,
            rotation: 0.0,
            repeat_edges: false,
            ..parameters()
        })
        .unwrap();
        let actual = lens_blur_pixels(
            view(extent, &pixels),
            extent,
            EffectRasterBounds::from_extent(extent),
            None,
            grade,
            &mut || Ok::<_, EffectFloatFrameError>(()),
        )
        .unwrap();
        let center = actual[25 * 67 + 33];
        assert!(center[3] > 0.0 && center[3] < 0.04, "{center:?}");
        assert!((center[0] - 4.0).abs() < 1.0e-5);
        assert!((center[1] - 2.0).abs() < 1.0e-5);
    }
}
