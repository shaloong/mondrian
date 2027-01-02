//! Complete-raster kernels for scalar Float32 graphs. The graph input is
//! the authoring grid. A frame carries its actual allocation and sampling.
//! Conflating those grids moves layer-space marks after Grow Bounds.
use super::{image_values, EffectFloatExecutionError as Error};
use crate::{
    AuxiliaryFloatFrame, AuxiliarySampling, EffectFloatFrame, EffectFloatFrameError,
    EffectFloatImageLayout, EffectFrameExtent, EffectGraphNode, EffectGraphNodeId,
    EffectProcessorControl, EffectRasterBounds, EffectRenderOp,
};

/// Kernels whose source-local and external-map paths have the same contract.
/// Keep references to compiled controls, including the large lighting grades.
pub(super) enum MapKernel<'a> {
    Vector(&'a crate::VectorBlurGrade),
    Lens(&'a crate::CameraLensBlurGrade),
    Environment(&'a crate::environment_map::EnvironmentMapGrade),
    Surface(&'a crate::surface_map::SurfaceMapGrade),
    Lighting(&'a crate::lighting_effects::LightingGrade),
    Glass(
        &'a crate::GlassGrade,
        Option<&'a crate::GlassSceneLighting>,
        Option<crate::GlassProjection>,
    ),
}

pub(super) enum ScalarSpatial<'a> {
    Map(MapKernel<'a>),
    Converter(&'a crate::VrConverterGrade),
    Grow(&'a crate::GrowBoundsGrade),
    Magnify(&'a crate::MagnifyGrade),
    Upscale(&'a crate::DetailPreservingUpscaleGrade),
    Liquify(&'a crate::liquify::LiquifyFrame),
    Repair(&'a crate::dead_pixel_fixer::DeadPixelGrade),
    Paint(&'a crate::paint::PaintFrame),
    Film(&'a crate::film_damage::FilmDamage),
    Lightning(&'a crate::advanced_lightning::AdvancedLightningGrade),
}

impl EffectRenderOp {
    pub(super) fn map_kernel(&self) -> Option<MapKernel<'_>> {
        match self {
            Self::VectorBlur { grade } => Some(MapKernel::Vector(grade)),
            Self::CameraLensBlur { grade }
            | crate::EffectRenderOp::DepthBlur {
                grade: crate::DepthBlurGrade { kernel: grade, .. },
            } => Some(MapKernel::Lens(grade)),
            Self::EnvironmentMap { grade } => Some(MapKernel::Environment(grade)),
            Self::SurfaceMap { grade } => Some(MapKernel::Surface(grade)),
            Self::LightingEffects { grade } => Some(MapKernel::Lighting(grade)),
            Self::Glass { grade, lighting, projection } => {
                Some(MapKernel::Glass(grade, lighting.as_deref(), *projection))
            }
            _ => None,
        }
    }

    /// Capability and dispatch are one selection. A newly admitted kernel
    /// requires an exhaustive execution arm, even in CPU-only builds.
    pub(super) fn scalar_f32_spatial(&self) -> Option<ScalarSpatial<'_>> {
        Some(match self {
            Self::VrConverter { grade } => ScalarSpatial::Converter(grade),
            Self::GrowBounds { grade } => ScalarSpatial::Grow(grade),
            Self::Magnify { grade } if !grade.raster_change().is_identity() => {
                ScalarSpatial::Magnify(grade)
            }
            Self::DetailPreservingUpscale { grade } => ScalarSpatial::Upscale(grade),
            Self::Liquify { grade } => ScalarSpatial::Liquify(grade),
            Self::DeadPixelFixer { grade } => ScalarSpatial::Repair(grade),
            Self::Paint { grade } => ScalarSpatial::Paint(grade),
            Self::FilmDamage { grade } => ScalarSpatial::Film(grade),
            Self::AdvancedLightning { grade } => ScalarSpatial::Lightning(grade),
            _ => ScalarSpatial::Map(self.map_kernel()?),
        })
    }
}

impl MapKernel<'_> {
    pub(super) fn execute(
        self,
        frame: EffectFloatFrame,
        original: crate::EffectRasterStage,
        map: Option<(AuxiliaryFloatFrame<'_>, AuxiliarySampling)>,
        node: EffectGraphNodeId,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFloatFrame, Error> {
        Ok(match self {
            Self::Vector(grade) => {
                crate::vector_blur::execute_vector_blur_node(frame, original, map, *grade, control)?
            }
            Self::Lens(grade) => crate::camera_lens_blur::execute_lens_blur_node(
                frame, original, map, *grade, control,
            )?,
            Self::Environment(grade) => crate::environment_map::apply_environment_map_controlled(
                frame, original, map, *grade, control,
            )?,
            Self::Surface(grade) => crate::surface_map::apply_surface_map_controlled(
                frame, original, map, *grade, control,
            )?,
            Self::Lighting(grade) => crate::lighting_effects::apply_lighting_effects_controlled(
                frame, original, map, *grade, control,
            )?,
            Self::Glass(grade, lighting, projection) => crate::glass::execute_glass_node(
                frame, *grade, lighting, projection, original, map, node, control,
            )?,
        })
    }
}

impl ScalarSpatial<'_> {
    pub(super) fn execute(
        self,
        frame: EffectFloatFrame,
        original: crate::EffectRasterStage,
        node: EffectGraphNodeId,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFloatFrame, Error> {
        Ok(match self {
            Self::Map(kernel) => kernel.execute(frame, original, None, node, control)?,
            Self::Converter(grade) => crate::apply_vr_converter_controlled(frame, *grade, control)?,
            Self::Grow(grade) => crate::apply_grow_bounds_controlled(&frame, *grade, control)?,
            Self::Magnify(grade) => crate::magnify::execute_magnify_node(frame, *grade, control)?,
            Self::Upscale(grade) => {
                crate::apply_detail_preserving_upscale_controlled(frame, *grade, control)?
            }
            Self::Liquify(grade) => {
                crate::liquify::execute_liquify_node(frame, original, grade, control)?
            }
            Self::Repair(grade) => {
                crate::dead_pixel_fixer::execute_dead_pixel_node(frame, original, grade, control)?
            }
            Self::Paint(grade) => {
                crate::paint::execute_paint_node(frame, original, grade, control)?
            }
            Self::Film(grade) => {
                crate::film_damage::apply_film_damage_controlled(frame, original, *grade, control)?
            }
            Self::Lightning(grade) => {
                crate::advanced_lightning::apply_advanced_lightning_controlled(
                    frame, original, *grade, control,
                )?
            }
        })
    }
}

/// Map kernels own their finite-coverage conversion and can bypass it for
/// identity grades. In-place kernels (including ContourLights) require straight
/// coverage before accessing samples. An empty image carries no new pixels.
pub(super) fn auxiliary_layout(
    node: &EffectGraphNode,
    input: EffectFloatImageLayout,
    nominal: EffectFrameExtent,
    op: &EffectRenderOp,
    output_matte: bool,
) -> Result<EffectFloatImageLayout, Error> {
    let mask = output_matte && matches!(op, EffectRenderOp::SetMatte { .. });
    let identity = op.map_kernel().is_some_and(|kernel| match kernel {
        MapKernel::Vector(grade) => grade.is_identity(),
        MapKernel::Lens(grade) => grade.is_identity(),
        MapKernel::Lighting(grade) => grade.is_identity(),
        MapKernel::Glass(..) | MapKernel::Surface(_) | MapKernel::Environment(_) => false,
    });
    if !mask && (input.raster().is_none() || identity) {
        return Ok(input);
    }
    let mut format = input.format().with_alpha(mondrian_core::ColorFrameAlpha::StraightCoverage);
    if mask {
        format = format.with_domain(crate::EffectColorDomain::AlphaMask);
    }
    output_layout(node, image_values::with_format(input, format)?, nominal)
}

/// Both layout queries and pixel execution apply the same compiled change to
/// the producer's actual raster. Never clip a newly grown image to its old
/// support, or assume a signed origin can be shifted without overflow.
pub(super) fn output_layout(
    node: &EffectGraphNode,
    input: EffectFloatImageLayout,
    nominal: EffectFrameExtent,
) -> Result<EffectFloatImageLayout, Error> {
    let Some((extent, origin)) = input.raster() else {
        return Ok(input);
    };
    let change = node.raster_change();
    if change.is_identity() {
        return Ok(input);
    }
    let overflow = EffectFloatFrameError::ExtentOverflow;
    let bounds = EffectRasterBounds::from_extent(extent).checked_apply(change).ok_or(overflow)?;
    let [dx, dy] = bounds.origin();
    let origin = [
        origin[0].checked_add(dx).ok_or(EffectFloatFrameError::ExtentOverflow)?,
        origin[1].checked_add(dy).ok_or(EffectFloatFrameError::ExtentOverflow)?,
    ];
    let output = EffectFloatImageLayout::new(
        Some((bounds.extent(), origin)),
        input.format(),
        input.sampling(),
    )?;
    Ok(if input.support().is_some() {
        output.with_support(image_values::rectangular_support(
            bounds.extent(),
            origin,
            nominal,
            input.sampling(),
        )?)?
    } else {
        output
    })
}
