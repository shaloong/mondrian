use super::*;
use crate::{
    EffectFloatExecutionError as Error, EffectFloatFrame, EffectFloatFrameError,
    EffectProcessorControl,
};
use mondrian_core::ColorFrameAlpha;

pub fn vr_converter_frame_f32(
    source: EffectFloatFrame,
    grade: VrConverterGrade,
) -> Result<EffectFloatFrame, Error> {
    apply_vr_converter_controlled(source, grade, &mut EffectProcessorControl::uncancelled())
}

/// Work directly on native eye rectangles. The target is the only frame
/// allocation. A malformed atlas cannot acquire a larger destination.
pub fn apply_vr_converter_controlled(
    source: EffectFloatFrame,
    grade: VrConverterGrade,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatFrame, Error> {
    let mut check = || control.checkpoint().map_err(|reason| Error::Stopped { reason });
    check()?;
    let input = source.extent();
    let extent = grade.output_extent();
    let direct = grade.direct(input);
    if input.is_empty() || (direct && grade.input != VrProjection::Fisheye) {
        return Ok(source);
    }
    if !grade.accepts_input(input) {
        return Err(EffectFloatFrameError::GridExtentMismatch {
            expected: grade.minimum_input_extent(),
            actual: input,
        }
        .into());
    }
    let size = [extent.width(), extent.height()];
    let count = (size[0] as usize)
        .checked_mul(size[1] as usize)
        .ok_or(EffectFloatFrameError::ExtentOverflow)?;
    let required_bytes = count.checked_mul(16).ok_or(EffectFloatFrameError::ExtentOverflow)?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(count)
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable { required_bytes })?;
    let origin = Rect::eyes([input.width(), input.height()], grade.layout);
    let target = Rect::eyes(size, grade.layout);
    let samplers = origin.map(|eye| {
        SphereSampler::for_eye(
            source.pixels(),
            input.width(),
            grade.input.into(),
            eye,
            grade.lens,
            source.format().alpha().is_premultiplied(),
        )
    });
    for y in 0..size[1] as i32 {
        for x in 0..size[0] as i32 {
            if x & 1023 == 0 {
                check()?;
            }
            let at = [x, y];
            let eye = usize::from(!target[0].contains(at));
            let sample = if direct {
                if in_circle(target[eye].plane(at)) {
                    source.pixels()[y as usize * input.width() as usize + x as usize]
                } else {
                    [0.; 4]
                }
            } else {
                grade
                    .direction(target[eye], at)
                    .map(|direction| samplers[eye].sample(direction, true))
                    .unwrap_or([0.; 4])
            };
            pixels.push(sample);
        }
    }
    let mut format = source.format();
    if format.alpha() == ColorFrameAlpha::Opaque {
        format = format.with_alpha(ColorFrameAlpha::StraightCoverage);
    }
    EffectFloatFrame::from_pixels_controlled(extent, format, source.sampling(), pixels, &mut check)
}
