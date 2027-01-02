//! Stream the original pixels once. Every batch observes the same pair of
//! frames and keeps stable point IDs until the end of a shot.
use super::{
    evidence::Builder, request::invalid, CameraAnalysis, CameraMethod, CameraRequest, MAX_SHOTS,
};
use crate::tracking::{
    bounds::{self, MAX_POINTS},
    points::select_camera_points,
    proxy::{appearance_change, check},
    trajectories::{advance, PointSample, PointTracks},
    PointMatch, PointTrackingFrame, TrackingError,
};
use mondrian_core::{ResolvedPictureGeometry, TimelineTime};

type Batches = Vec<Vec<PointSample>>;

fn seed(
    frame: &PointTrackingFrame,
    time: TimelineTime,
    request: CameraRequest,
    cancel: &mut impl FnMut() -> bool,
) -> Result<Batches, TrackingError> {
    let points = select_camera_points(frame, request.features(), request.matching(), cancel)?;
    let minimum = if request.method == CameraMethod::Rotation {
        6
    } else {
        super::MIN_POINTS
    };
    if points.len() < minimum {
        return Err(TrackingError::InsufficientTexture);
    }
    Ok(points
        .chunks(MAX_POINTS)
        .map(|batch| {
            let observations = batch
                .iter()
                .copied()
                .map(|position| PointMatch::Tracked {
                    position,
                    confidence: 1.,
                    round_trip_error_px: 0.,
                })
                .collect();
            vec![PointSample { time, observations }]
        })
        .collect())
}

fn measured(row: &PointSample) -> usize {
    row.observations
        .iter()
        .filter(|p| matches!(p,PointMatch::Tracked{confidence,..} if *confidence>=0.35))
        .count()
}

fn assemble(
    batches: Batches,
    request: CameraRequest,
    raster: [u32; 2],
) -> Result<Vec<PointTracks>, TrackingError> {
    batches
        .into_iter()
        .map(|rows| PointTracks::camera_batch(raster, request.matching(), rows))
        .collect()
}

impl CameraAnalysis {
    pub fn analyze<E: From<TrackingError>>(
        request: CameraRequest,
        picture: ResolvedPictureGeometry,
        times: &[TimelineTime],
        mut load: impl FnMut(usize) -> Result<PointTrackingFrame, E>,
        mut canceled: impl FnMut() -> bool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<Self, E> {
        request.validate(times.len())?;
        if times.windows(2).any(|p| p[0] >= p[1]) {
            return Err(invalid("camera times must increase").into());
        }
        check(&mut canceled)?;
        let mut previous = load(0)?;
        let raster = [previous.width(), previous.height()];
        if !bounds::valid_raster(raster) {
            return Err(TrackingError::InvalidFrameExtent.into());
        }
        let lens = request.lens(picture, raster)?;
        let mut output = Builder::new(request, lens, previous.working_space());
        let mut batches = seed(&previous, times[0], request, &mut canceled)?;
        let mut shots = 1;
        progress(1, times.len());
        for (i, &time) in times.iter().enumerate().skip(1) {
            check(&mut canceled)?;
            let next = load(i)?;
            if [next.width(), next.height()] != raster
                || previous.working_space() != next.working_space()
            {
                return Err(TrackingError::FrameExtentMismatch.into());
            }
            let mut prior = 0;
            let mut current = 0;
            for rows in &mut batches {
                let last = rows.last().expect("seeded camera batch");
                prior += measured(last);
                let observations = advance(
                    &previous,
                    &next,
                    &last.observations,
                    request.matching(),
                    &mut canceled,
                )?;
                let row = PointSample { time, observations };
                current += measured(&row);
                rows.push(row);
            }
            if current * 4 < prior && appearance_change(&previous, &next) {
                shots += 1;
                if shots > MAX_SHOTS {
                    return Err(invalid("camera shot limit exceeded").into());
                }
                for rows in &mut batches {
                    rows.pop();
                }
                output.push(&assemble(batches, request, raster)?, &mut canceled)?;
                batches = seed(&next, time, request, &mut canceled)?;
            }
            previous = next;
            progress(i + 1, times.len());
        }
        drop(previous);
        output.push(&assemble(batches, request, raster)?, &mut canceled)?;
        check(&mut canceled)?;
        let result = output.finish()?;
        check(&mut canceled)?;
        Ok(result)
    }
}
