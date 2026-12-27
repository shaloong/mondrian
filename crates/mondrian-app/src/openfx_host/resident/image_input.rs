//! Shared checked raster/support projection for native Source delivery.
use super::*;
use mondrian_effects::EffectProcessorInputSupport;
use source_input::{InputBounds as OpenFxInputBounds, InputGeometry as OpenFxInputGeometry};
fn input_unavailable(reason: impl Into<String>) -> OpenFxHostError {
    OpenFxHostError::InputFailed(Box::new(
        mondrian_effects::EffectExecutionError::InputUnavailable { reason: reason.into() },
    ))
}

// Producer coordinates remain unchanged on a shared plane. A different integer
// reference requires a canonical translation, checked by the same native grid
// policy as source transport; representational collapse is an error, not absence.
pub(crate) fn native_input_domain(
    extent: mondrian_effects::EffectFrameExtent,
    origin: [i32; 2],
    sampling: mondrian_core::ImageSampling,
    support: EffectProcessorInputSupport,
    reference_height: u32,
) -> Result<(OpenFxInputBounds, [f64; 4]), OpenFxHostError> {
    let EffectProcessorInputSupport::Producer(support) = support else {
        let y = native_source_y(origin[1], extent.height(), reference_height)?;
        let bounds = OpenFxInputBounds::from_extent(origin[0], y, extent)?;
        return Ok((bounds, bounds.canonical_region(sampling)?));
    };
    native_support_domain(support, sampling, reference_height)
}

pub(super) fn native_support_domain(
    support: mondrian_effects::EffectImageSupport,
    sampling: mondrian_core::ImageSampling,
    reference_height: u32,
) -> Result<(OpenFxInputBounds, [f64; 4]), OpenFxHostError> {
    let bad =
        || input_unavailable("producer source support cannot be represented on consumer plane");
    let support = support
        .rebase_raster_reference([0, i64::from(reference_height)], sampling)
        .map_err(|_| bad())?;
    let pixels = support.pixel_region();
    let mut translated = [0; 4];
    for (i, value) in pixels.into_iter().enumerate() {
        translated[i] = i32::try_from(value).map_err(|_| bad())?;
    }
    let bounds = OpenFxInputBounds {
        x1: translated[0],
        y1: translated[1],
        x2: translated[2],
        y2: translated[3],
    };
    let canonical = support.continuous_region();
    if !bounds.matches_support(canonical, sampling) {
        return Err(bad());
    }
    Ok((bounds, canonical))
}

pub(crate) fn source_geometry(
    time: f64,
    extent: mondrian_effects::EffectFrameExtent,
    origin: [i32; 2],
    sampling: mondrian_core::ImageSampling,
    support: EffectProcessorInputSupport,
    reference_height: u32,
) -> Result<OpenFxInputGeometry, OpenFxHostError> {
    let (bounds, canonical_rod) =
        native_input_domain(extent, origin, sampling, support, reference_height)?;
    Ok(OpenFxInputGeometry {
        time,
        x: bounds.x1,
        y: bounds.y1,
        width: i32::try_from(i64::from(bounds.x2) - i64::from(bounds.x1))
            .map_err(|_| input_unavailable("Source support width overflows"))?,
        height: i32::try_from(i64::from(bounds.y2) - i64::from(bounds.y1))
            .map_err(|_| input_unavailable("Source support height overflows"))?,
        pixel_aspect_ratio: sampling.sample_aspect_ratio().to_f64(),
        canonical_rod,
    })
}

pub(crate) fn native_source_y(
    raster_y: i32,
    source_height: u32,
    reference_height: u32,
) -> Result<i32, OpenFxHostError> {
    i32::try_from(i64::from(reference_height) - i64::from(raster_y) - i64::from(source_height))
        .map_err(|_| input_unavailable("source origin cannot be represented in native coordinates"))
}
