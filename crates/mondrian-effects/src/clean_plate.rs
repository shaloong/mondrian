//! Exact Clip-grid references and bounded Float32 reduction for Clean Plate.

use mondrian_core::{
    FramePosition, FrameRounding, Rational, TimelineTime, TimelineTimeError, TimelineTimeRange,
};

use crate::stabilization::{
    StabilizationAnalysis, StabilizationError, StabilizationFraming, StabilizationMotion,
    StabilizationPath,
};
use crate::{EffectProcessorControl, EffectProcessorStopReason};

mod alignment;
pub use alignment::{CleanPlateAlignedFrame, CleanPlateReprojection};
mod occlusion;
pub use occlusion::{
    accumulate_visible_band_f32, CleanPlateOcclusion, MISSING as CLEAN_PLATE_MISSING,
};

pub const CLEAN_PLATE_MAX_REFERENCES: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CleanPlateSampling {
    Median,
    Average,
    Maximum,
}

/// Author-selected coordinate frame for the reconstructed plate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CleanPlateAlignmentMode {
    Stable,
    Frozen,
    Following,
}

/// Frozen controls for a single host-reduced picture on the entering edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CleanPlateGrade {
    count: u16,
    sampling: CleanPlateSampling,
    alignment: CleanPlateAlignmentMode,
    edge_extension_bits: u32,
}

impl CleanPlateGrade {
    /// Validate reference count, sampling, registration and edge extension.
    pub fn new(
        count: usize,
        sampling: CleanPlateSampling,
        alignment: CleanPlateAlignmentMode,
        edge_extension: f32,
    ) -> Result<Self, CleanPlateError> {
        validate_reference_count(count)?;
        if !(0.0..=100.0).contains(&edge_extension) {
            return Err(CleanPlateError::EdgeExtension);
        }
        Ok(Self {
            count: count as u16,
            sampling,
            alignment,
            edge_extension_bits: (edge_extension + 0.0).to_bits(),
        })
    }

    /// Number of reference frames used to construct the plate.
    pub const fn count(self) -> usize {
        self.count as usize
    }

    /// Temporal selection policy for the reference frames.
    pub const fn sampling(self) -> CleanPlateSampling {
        self.sampling
    }

    /// Registration method applied to the selected references.
    pub const fn alignment(self) -> CleanPlateAlignmentMode {
        self.alignment
    }

    /// Amount of edge extension in percent.
    pub const fn edge_extension(self) -> f32 {
        f32::from_bits(self.edge_extension_bits)
    }
}

pub(crate) const PLATE_SAMPLING: crate::AuxiliarySampling = crate::AuxiliarySampling::new(
    crate::AuxiliaryCoordinateMapping::PrimaryGrid,
    crate::AuxiliaryFilter::Nearest,
    crate::AuxiliaryOutOfBounds::Clamp,
);

pub(crate) fn plate_copy_grade() -> crate::SetChannelsGrade {
    use crate::SetChannelsSource::{Alpha, Blue, Green, Red};
    crate::SetChannelsGrade::new(
        [Some(Red), Some(Green), Some(Blue), Some(Alpha)],
        true,
        [0.0; 3],
    )
    .expect("copy channels require no luminance coefficients")
}

/// Copy the completed resource at the entering grid, including the plate's coverage.
pub(crate) fn copy_plate_region<E>(
    primary: &mut [[f32; 4]],
    region: crate::adjustment::EffectRasterRegion,
    plate: crate::AuxiliaryFloatFrame<'_>,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let extent = crate::EffectFrameExtent::new(region.frame_width(), region.frame_height());
    if plate.frame.extent() != extent {
        return Ok(false);
    }
    if primary.is_empty() {
        return Ok(true);
    }
    let stride = extent.width() as usize;
    let (Ok(x), Ok(y)) = (usize::try_from(region.x()), usize::try_from(region.y())) else {
        return Ok(false);
    };
    let rows = plate.frame.pixels().chunks_exact(stride).skip(y);
    for (destination, source) in primary.chunks_exact_mut(region.width() as usize).zip(rows) {
        checkpoint()?;
        destination.copy_from_slice(&source[x..x + destination.len()]);
    }
    Ok(true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanPlateWindow {
    Frozen,
    Current,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanPlateTracking {
    Stable,
    Following,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CleanPlateReference {
    pub time: TimelineTime,
    /// Source translation in normalized complete-raster coordinates.
    pub source_offset: [f64; 2],
}

#[derive(Debug, thiserror::Error)]
pub enum CleanPlateError {
    #[error("Clean Plate requires 1–200 references, got {0}")]
    ReferenceCount(usize),
    #[error("Clean Plate edge extension must be within 0–100 pixels")]
    EdgeExtension,
    #[error("Clean Plate requires a positive Clip frame rate")]
    FrameRate,
    #[error("the available interval contains no Clip-grid references")]
    EmptyWindow,
    #[error("Clean Plate reference bands must have the same nonzero length as the output")]
    BandLength,
    #[error("Clean Plate reprojection requires finite controls and a nonempty grid")]
    Reprojection,
    #[error("the Clean Plate band lies outside its complete grid")]
    BandRegion,
    #[error("the source tile does not cover the required Clean Plate taps on the same grid")]
    MissingSourceTaps,
    #[error("Clean Plate requires straight normalized coverage or opaque input")]
    InputAlpha,
    #[error("Clean Plate streaming requires an average or maximum reference in order")]
    StreamingReference,
    #[error("Clean Plate mask workspace exceeds addressable memory")]
    MaskWorkspace,
    #[error(transparent)]
    Mask(#[from] crate::mask_raster::MaskRasterError),
    #[error(transparent)]
    InputFrame(#[from] crate::EffectFloatFrameError),
    #[error("Clean Plate band execution stopped: {0:?}")]
    Stopped(EffectProcessorStopReason),
    #[error(transparent)]
    Timing(#[from] TimelineTimeError),
    #[error(transparent)]
    Tracking(#[from] StabilizationError),
}

/// Select a unique window on the exact Clip grid, starting at the owner's trim.
/// `available` is the half-open range for this request, such as a measured shot.
pub fn clean_plate_reference_times(
    owner: TimelineTimeRange,
    available: TimelineTimeRange,
    rate: Rational,
    current: TimelineTime,
    count: usize,
    window: CleanPlateWindow,
) -> Result<Vec<TimelineTime>, CleanPlateError> {
    validate_reference_count(count)?;
    if rate.num <= 0 || rate.den <= 0 {
        return Err(CleanPlateError::FrameRate);
    }
    let start = owner.start.max(available.start);
    let stop = owner.end()?.min(available.end()?);
    if start >= stop {
        return Err(CleanPlateError::EmptyWindow);
    }

    let frame_at = |time: TimelineTime, rounding| {
        time.checked_sub(owner.start)?
            .to_frame_position(rate, rounding)
            .map(|value| value.frame)
    };
    let first = frame_at(start, FrameRounding::Ceil)?;
    let end = frame_at(stop, FrameRounding::Ceil)?;
    if first >= end {
        return Err(CleanPlateError::EmptyWindow);
    }

    // Both ordinals are nonnegative and measured from the same trim start.
    let count = (count as i64).min(end - first);
    let first = match window {
        CleanPlateWindow::Frozen => first,
        CleanPlateWindow::Current => {
            let current = current.clamp(start, stop);
            let frame = frame_at(current, FrameRounding::Floor)?;
            // An even window includes one more future sample until a trim edge.
            (frame - (count - 1) / 2).clamp(first, end - count)
        }
    };
    let time_base = Rational::new(rate.den, rate.num);
    (first..first + count)
        .map(|frame| {
            let offset = TimelineTime::from_frame_position(FramePosition::new(frame, time_base))?;
            Ok(owner.start.checked_add(offset)?)
        })
        .collect()
}

/// A measured camera path prepared once and reused across seeks in the same Clip.
#[derive(Debug)]
pub struct CleanPlateTrack {
    path: StabilizationPath,
    boundaries: Box<[TimelineTime]>,
}

impl CleanPlateTrack {
    /// Prepare a motion-locked reference track from the completed stabilization analysis.
    pub fn new(
        analysis: &StabilizationAnalysis,
        canceled: impl FnMut() -> bool,
    ) -> Result<Self, CleanPlateError> {
        // Reference alignment accepts translations, never discard the
        // rotational or projective part of a track from a different owner.
        if analysis.method() != crate::stabilization::StabilizationMethod::Translation {
            return Err(StabilizationError::InvalidAnalysis.into());
        }
        let path = analysis.prepare_path(
            StabilizationMotion::Lock,
            StabilizationFraming::ExposeEdges,
            1.0,
            canceled,
        )?;
        let boundaries = analysis
            .samples()
            .iter()
            .filter(|sample| sample.link.starts_segment())
            .map(|sample| sample.time)
            .chain(std::iter::once(analysis.analysis_interval().1))
            .collect();
        Ok(Self { path, boundaries })
    }

    /// Select references from the current measured segment and bind inverse sample offsets.
    pub fn references(
        &self,
        owner: TimelineTimeRange,
        rate: Rational,
        current: TimelineTime,
        count: usize,
        alignment: CleanPlateTracking,
    ) -> Result<Vec<CleanPlateReference>, CleanPlateError> {
        let split = self.boundaries.partition_point(|&boundary| boundary <= current);
        if split == 0 || split == self.boundaries.len() {
            return Err(StabilizationError::OutsideAnalysis.into());
        }
        let (start, end) = (self.boundaries[split - 1], self.boundaries[split]);
        let segment = TimelineTimeRange::new(start, end.checked_sub(start)?)?;
        let times = clean_plate_reference_times(
            owner,
            segment,
            rate,
            current,
            count,
            CleanPlateWindow::Current,
        )?;
        let anchor = match alignment {
            CleanPlateTracking::Stable => [0.0; 2],
            CleanPlateTracking::Following => self.path.view_at(current)?.source_offset,
        };
        times
            .into_iter()
            .map(|time| {
                let view = self.path.view_at(time)?;
                Ok(CleanPlateReference {
                    time,
                    source_offset: std::array::from_fn(|axis| {
                        view.source_offset[axis] - anchor[axis]
                    }),
                })
            })
            .collect()
    }
}

/// Reduce equally sized bands of aligned straight RGBA samples in reference order.
/// Inputs hold finite RGB and normalized coverage or CLEAN_PLATE_MISSING.
/// Empty sets retain that marker for the host to resolve before publication.
pub fn reduce_clean_plate_band_f32(
    references: &[&[[f32; 4]]],
    sampling: CleanPlateSampling,
    output: &mut [[f32; 4]],
    control: &mut EffectProcessorControl<'_>,
) -> Result<(), CleanPlateError> {
    validate_reference_count(references.len())?;
    if output.is_empty() || references.iter().any(|band| band.len() != output.len()) {
        return Err(CleanPlateError::BandLength);
    }

    let mut scratch = [0.0; CLEAN_PLATE_MAX_REFERENCES];
    let mut visible = [[0.; 4]; CLEAN_PLATE_MAX_REFERENCES];
    for (index, pixel) in output.iter_mut().enumerate() {
        if index.is_multiple_of(64) {
            control.checkpoint().map_err(CleanPlateError::Stopped)?;
        }
        // Gather and associate once per pixel. The four median selections
        // then read a short contiguous set rather than revisiting the stack.
        let mut count = 0;
        for band in references {
            let sample = band[index];
            if sample[3] >= 0. {
                visible[count] = associate(sample);
                count += 1;
            }
        }
        if count == 0 {
            *pixel = occlusion::MISSING;
            continue;
        }
        let included = &visible[..count];
        let associated = match sampling {
            CleanPlateSampling::Median => median(included, &mut scratch[..count]),
            CleanPlateSampling::Average => {
                let weight = 1. / count as f32;
                let mut average = [0.0; 4];
                for &sample in included {
                    for (value, sample) in average.iter_mut().zip(sample) {
                        *value += sample * weight;
                    }
                }
                average
            }
            CleanPlateSampling::Maximum => {
                let mut maximum = [f32::NEG_INFINITY; 4];
                for &sample in included {
                    for (value, sample) in maximum.iter_mut().zip(sample) {
                        *value = value.max(sample);
                    }
                }
                maximum
            }
        };
        *pixel = finish(associated);
    }
    Ok(())
}

/// Update a band for one of its references in order. The first reference
/// initializes the accumulator, and the last one writes straight RGBA.
/// Intermediate values are associated working state and stay private to the
/// same render attempt until all references have been processed successfully.
pub fn accumulate_clean_plate_band_f32(
    reference: usize,
    count: usize,
    sampling: CleanPlateSampling,
    input: &[[f32; 4]],
    accumulator: &mut [[f32; 4]],
    control: &mut EffectProcessorControl<'_>,
) -> Result<(), CleanPlateError> {
    validate_reference_count(count)?;
    if reference >= count || sampling == CleanPlateSampling::Median {
        return Err(CleanPlateError::StreamingReference);
    }
    if input.is_empty() || input.len() != accumulator.len() {
        return Err(CleanPlateError::BandLength);
    }
    let weight = 1.0 / count as f32;
    let last = reference + 1 == count;
    for (index, (&input, state)) in input.iter().zip(accumulator).enumerate() {
        if index.is_multiple_of(256) {
            control.checkpoint().map_err(CleanPlateError::Stopped)?;
        }
        let value = associate(input);
        let value = match sampling {
            CleanPlateSampling::Average => {
                let previous = if reference == 0 { [0.0; 4] } else { *state };
                std::array::from_fn(|channel| previous[channel] + value[channel] * weight)
            }
            CleanPlateSampling::Maximum if reference == 0 => value,
            CleanPlateSampling::Maximum => {
                std::array::from_fn(|channel| state[channel].max(value[channel]))
            }
            CleanPlateSampling::Median => unreachable!("median is a band reduction"),
        };
        *state = if last { finish(value) } else { value };
    }
    Ok(())
}

fn validate_reference_count(count: usize) -> Result<(), CleanPlateError> {
    if (1..=CLEAN_PLATE_MAX_REFERENCES).contains(&count) {
        Ok(())
    } else {
        Err(CleanPlateError::ReferenceCount(count))
    }
}

fn associate([r, g, b, a]: [f32; 4]) -> [f32; 4] {
    [r * a, g * a, b * a, a]
}

fn finish([r, g, b, a]: [f32; 4]) -> [f32; 4] {
    if a <= 0.0 {
        return [0.0; 4];
    }
    // Component-wise maximum and median can produce a color whose division
    // by the reduced coverage falls outside the finite Float32 range.
    let finite = |component: f32| (component / a).clamp(-f32::MAX, f32::MAX);
    [finite(r), finite(g), finite(b), a.min(1.0)]
}

fn median(associated: &[[f32; 4]], values: &mut [f32]) -> [f32; 4] {
    let visible = associated.len();
    let midpoint = visible / 2;
    std::array::from_fn(|channel| {
        for (value, sample) in values.iter_mut().zip(associated) {
            *value = sample[channel];
        }
        let (lower, center, _) = values.select_nth_unstable_by(midpoint, f32::total_cmp);
        if visible.is_multiple_of(2) {
            let left = lower
                .iter()
                .copied()
                .max_by(f32::total_cmp)
                .expect("even window has a lower half");
            left * 0.5 + *center * 0.5
        } else {
            *center
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stabilization::StabilizationAnalyzer;
    use crate::tracking::TrackingFrame;
    use mondrian_core::mask_data::MaskTrackingSettings;

    #[test]
    fn clean_plate_reduction_keeps_missing_distinct_from_transparent_coverage() {
        let absent = CLEAN_PLATE_MISSING;
        let first = [absent, absent, [0.; 4]];
        let second = [absent, [1., -0.25, 0., 1.], [2., 0., 0., 1.]];
        for mode in [
            CleanPlateSampling::Average,
            CleanPlateSampling::Maximum,
            CleanPlateSampling::Median,
        ] {
            let mut result = [[0.; 4]; 3];
            reduce_clean_plate_band_f32(
                &[&first, &second],
                mode,
                &mut result,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
            assert_eq!(result[0], absent);
            assert_eq!(result[1], second[1]);
            assert_eq!(
                result[2],
                [
                    2.,
                    0.,
                    0.,
                    if mode == CleanPlateSampling::Maximum {
                        1.
                    } else {
                        0.5
                    }
                ]
            );
        }
    }

    fn time(numerator: i64, denominator: i64) -> TimelineTime {
        TimelineTime::new(numerator, denominator).unwrap()
    }

    #[test]
    fn frozen_references_follow_the_fractional_clip_grid_across_seeks() {
        let owner = TimelineTimeRange::new(time(1, 96), time(1, 5)).unwrap();
        let rate = Rational::new(24_000, 1_001);
        for current in [time(-2, 5), time(7, 48), time(1, 3)] {
            let actual = clean_plate_reference_times(
                owner,
                owner,
                rate,
                current,
                3,
                CleanPlateWindow::Frozen,
            )
            .unwrap();
            assert_eq!(
                actual,
                [time(1, 96), time(1_251, 24_000), time(2_252, 24_000)]
            );
        }
    }

    #[test]
    fn current_references_shift_at_edges_and_use_only_unique_samples() {
        let owner = TimelineTimeRange::new(time(-1, 96), time(1, 5)).unwrap();
        let rate = Rational::new(24_000, 1_001);
        let current = owner.end().unwrap();
        let actual =
            clean_plate_reference_times(owner, owner, rate, current, 3, CleanPlateWindow::Current)
                .unwrap();
        assert_eq!(
            actual,
            [
                time(1_752, 24_000),
                time(2_753, 24_000),
                time(3_754, 24_000)
            ]
        );
        let all = clean_plate_reference_times(
            owner,
            owner,
            rate,
            current,
            200,
            CleanPlateWindow::Current,
        )
        .unwrap();
        assert_eq!(all.len(), 5);
        assert!(all.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(all.iter().all(|&sample| owner.contains(sample) == Ok(true)));
    }

    #[test]
    fn a_measured_shot_boundary_never_reanchors_the_clip_grid() {
        let owner = TimelineTimeRange::new(time(1, 48), time(5, 24)).unwrap();
        let mut tracker = StabilizationAnalyzer::new(MaskTrackingSettings::default()).unwrap();
        let raster = TrackingFrame::new(16, 16, vec![0.5; 256]).unwrap();
        for (numerator, cut) in [(1, false), (3, false), (4, true), (7, false), (9, false)] {
            tracker.push_frame(time(numerator, 48), raster.clone(), cut, || false).unwrap();
        }
        let analysis = tracker.finish(owner.end().unwrap()).unwrap();
        let track = CleanPlateTrack::new(&analysis, || false).unwrap();
        let references = track
            .references(
                owner,
                Rational::new(24, 1),
                time(5, 48),
                3,
                CleanPlateTracking::Following,
            )
            .unwrap();
        assert_eq!(
            references.iter().map(|reference| reference.time).collect::<Vec<_>>(),
            [time(5, 48), time(7, 48), time(9, 48)]
        );
        assert!(references.iter().all(|reference| reference.source_offset == [0.0; 2]));
    }

    #[test]
    fn an_interval_without_a_grid_sample_returns_an_explicit_error() {
        let owner = TimelineTimeRange::new(TimelineTime::ZERO, time(1, 8)).unwrap();
        let available = TimelineTimeRange::new(time(1, 100), time(1, 100)).unwrap();
        assert!(matches!(
            clean_plate_reference_times(
                owner,
                available,
                Rational::new(24, 1),
                time(1, 100),
                1,
                CleanPlateWindow::Current
            ),
            Err(CleanPlateError::EmptyWindow)
        ));
    }

    #[test]
    fn all_reducers_process_an_aligned_band_using_associated_coverage() {
        let background = [1.5, -0.5, 0.75, 1.0];
        let foreground = [6.0, 0.5, 2.25, 1.0];
        let hidden = [100.0, 20.0, 99.0, 0.0];
        let first = [background, hidden];
        let second = [foreground, background];
        let third = [background, hidden];
        let references = [&first[..], &second[..], &third[..]];
        for (sampling, expected) in [
            (CleanPlateSampling::Median, [background, [0.0; 4]]),
            (
                CleanPlateSampling::Average,
                [[3.0, -1.0 / 6.0, 1.25, 1.0], [1.5, -0.5, 0.75, 1.0 / 3.0]],
            ),
            (
                CleanPlateSampling::Maximum,
                [foreground, [1.5, 0.0, 0.75, 1.0]],
            ),
        ] {
            let mut output = [[0.0; 4]; 2];
            reduce_clean_plate_band_f32(
                &references,
                sampling,
                &mut output,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
            for (actual, expected) in
                output.into_iter().flatten().zip(expected.into_iter().flatten())
            {
                assert!(
                    (actual - expected).abs() < 1.0e-6,
                    "{sampling:?}: {actual} != {expected}"
                );
            }
        }
    }

    #[test]
    fn exact_median_uses_both_center_values_for_200_references() {
        let samples = std::array::from_fn::<_, 200, _>(|index| {
            let value = (199 - index) as f32;
            [[value, -value, -2.0, 1.0]]
        });
        let references: Vec<&[[f32; 4]]> = samples.iter().map(|band| band.as_slice()).collect();
        let mut output = [[0.0; 4]];
        reduce_clean_plate_band_f32(
            &references,
            CleanPlateSampling::Median,
            &mut output,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(output, [[99.5, -99.5, -2.0, 1.0]]);
    }

    #[test]
    fn invalid_or_already_stopped_bands_do_not_touch_the_output() {
        let mut output = [[-1.0; 4]; 2];
        let inputs = [[2.0, 2.0, 2.0, 1.0]; 2];
        let mut stop = || Some(EffectProcessorStopReason::DeadlineExpired);
        assert!(matches!(
            reduce_clean_plate_band_f32(
                &[&inputs[..1]],
                CleanPlateSampling::Median,
                &mut output,
                &mut EffectProcessorControl::uncancelled()
            ),
            Err(CleanPlateError::BandLength)
        ));
        assert!(matches!(
            reduce_clean_plate_band_f32(
                &[&inputs],
                CleanPlateSampling::Median,
                &mut output,
                &mut EffectProcessorControl::new(&mut stop)
            ),
            Err(CleanPlateError::Stopped(
                EffectProcessorStopReason::DeadlineExpired
            ))
        ));
        assert_eq!(output, [[-1.0; 4]; 2]);
    }
}
