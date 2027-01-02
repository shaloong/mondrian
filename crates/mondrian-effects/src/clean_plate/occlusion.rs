//! Reject tracked foreground at the source texels of a historical reference.
//! Negative alpha is private to the aligned band/backing and never a picture.
use super::{associate, finish, CleanPlateError, CleanPlateSampling};
use crate::mask_raster::{ControlledMaskRasterError, PreparedMaskRaster};
use crate::{
    EffectFrameExtent, EffectNode, EffectPixelRoi, EffectProcessorControl, EffectType,
    MaskComponent,
};
use mondrian_core::{MaskId, TimelineTime};

/// Reserved aligned-band value. Legal source pixels have alpha in `[0, 1]`.
/// The host must resolve this marker before publishing the reduced image.
pub const MISSING: [f32; 4] = [0., 0., 0., -1.];
const STRIPE: u32 = 16;

/// Borrowed through a stage-certified input. Only completed tracking lineages
/// identify a moving foreground. A hand-drawn static matte still limits the
/// output blend, without removing the same area from all historical pictures.
#[derive(Clone, Copy)]
pub struct CleanPlateOcclusion<'a> {
    masks: &'a [MaskComponent],
    target: Option<MaskId>,
}

impl<'a> CleanPlateOcclusion<'a> {
    pub(crate) fn new(effect: &EffectNode, masks: &'a [MaskComponent]) -> Option<Self> {
        if effect.effect_type != EffectType::ObjectRemoval {
            return None;
        }
        // The graph builder already rejected disabled, ambiguous and absent IDs.
        let parameter = EffectType::ObjectRemoval.parameter_id("target_mask").ok()?;
        let target = effect.evaluate_mask_reference_parameter(&parameter)?;
        let selection = Self { masks, target };
        selection.tracks().next().map(|_| selection)
    }

    fn tracks(self) -> impl Iterator<Item = &'a MaskComponent> {
        self.masks.iter().filter(move |m| {
            m.enabled && m.tracking.is_some() && self.target.is_none_or(|id| id == m.id)
        })
    }

    /// One shared coverage plane and one mask stripe at a time. Linear path
    /// interpolation never adds points to either of its bracketing keys.
    pub fn workspace_bytes(self, extent: EffectFrameExtent) -> Result<usize, CleanPlateError> {
        let mut geometry = 0;
        for mask in self.tracks() {
            for key in mask.shape_keyframes.iter() {
                geometry = geometry.max(PreparedMaskRaster::working_bytes_for_shape(&key.shape)?);
            }
        }
        let h = extent.height() as usize;
        h.checked_add(h.min(STRIPE as usize))
            .and_then(|v| v.checked_mul(extent.width() as usize))
            .and_then(|n| n.checked_mul(size_of::<f32>()))
            .and_then(|n| n.checked_add(geometry))
            .ok_or(CleanPlateError::MaskWorkspace)
    }

    /// Evaluate the exact reference time of the Clip, before retime to media.
    /// Outside a tracked interval there is no evidence of visibility. Return
    /// None so the renderer can retire the reference without decoding it.
    pub fn coverage(
        self,
        time: TimelineTime,
        extent: EffectFrameExtent,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Option<Vec<f32>>, CleanPlateError> {
        let mut check = || control.checkpoint().map_err(CleanPlateError::Stopped);
        check()?;
        let unknown = self.tracks().any(|mask| {
            mask.tracking
                .as_ref()
                .is_none_or(|track| !(track.range_start..=track.range_end).contains(&time))
        });
        if unknown {
            return Ok(None);
        }
        let n = (extent.width() as usize)
            .checked_mul(extent.height() as usize)
            .ok_or(CleanPlateError::MaskWorkspace)?;
        let mut coverage = Vec::new();
        coverage.try_reserve_exact(n).map_err(|_| CleanPlateError::MaskWorkspace)?;
        let error = |e| match e {
            ControlledMaskRasterError::Checkpoint(e) => e,
            ControlledMaskRasterError::Raster(e) => CleanPlateError::Mask(e),
        };
        for (index, mask) in self.tracks().enumerate() {
            check()?;
            let sample = mask.evaluate_at(time);
            let raster = PreparedMaskRaster::prepare_controlled(
                &sample.shape,
                extent,
                sample.feather,
                sample.expansion,
                sample.opacity,
                &mut check,
            )
            .map_err(error)?;
            for y in (0..extent.height()).step_by(STRIPE as usize) {
                let region =
                    EffectPixelRoi::new(0, y, extent.width(), STRIPE.min(extent.height() - y));
                let stripe =
                    raster.rasterize_alpha_controlled(region, &mut check).map_err(error)?;
                let values = stripe.into_iter().map(|a| if sample.invert { 1. - a } else { a });
                if index == 0 {
                    coverage.extend(values);
                } else {
                    let start = y as usize * extent.width() as usize;
                    for (left, right) in coverage[start..].iter_mut().zip(values) {
                        *left = crate::mask_raster::combine_mask_coverage(
                            *left,
                            right,
                            crate::MaskCombineMode::Coverage(sample.mask_op),
                        );
                    }
                }
            }
        }
        Ok(Some(coverage))
    }
}

/// Streaming reduction with one byte per pixel for the number of included
/// samples. A transparent sample is real evidence. A rejected sample is absent.
/// A negative alpha in the unpublished result requests the entering pixel.
pub fn accumulate_visible_band_f32(
    input: &[[f32; 4]],
    sampling: CleanPlateSampling,
    accumulator: &mut [[f32; 4]],
    counts: &mut [u8],
    last: bool,
    control: &mut EffectProcessorControl<'_>,
) -> Result<(), CleanPlateError> {
    if sampling == CleanPlateSampling::Median {
        return Err(CleanPlateError::StreamingReference);
    }
    if input.is_empty() || input.len() != accumulator.len() || input.len() != counts.len() {
        return Err(CleanPlateError::BandLength);
    }
    for (index, ((&pixel, sum), n)) in input.iter().zip(accumulator).zip(counts).enumerate() {
        if index.is_multiple_of(256) {
            control.checkpoint().map_err(CleanPlateError::Stopped)?;
        }
        if pixel[3] >= 0. {
            let value = associate(pixel);
            *n = n.checked_add(1).ok_or(CleanPlateError::StreamingReference)?;
            *sum = if *n == 1 {
                value
            } else if sampling == CleanPlateSampling::Maximum {
                std::array::from_fn(|i| sum[i].max(value[i]))
            } else {
                let weight = 1. / f32::from(*n);
                std::array::from_fn(|i| sum[i] * (1. - weight) + value[i] * weight)
            };
        }
        if last {
            *sum = if *n == 0 { MISSING } else { finish(*sum) };
        }
    }
    Ok(())
}
