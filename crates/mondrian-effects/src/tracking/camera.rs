//! Calibrated reconstruction from measured point tracks. Every shot establishes
//! an independent, relative world. No pose is predicted across a missing frame.
mod algebra;
mod capture;
mod evidence;
mod request;
pub use evidence::{CameraAnalysis, CameraFrame, CameraMarker};
pub use request::{CameraMethod, CameraRequest, ShotType};
pub(super) const MAX_FEATURES: usize = 60;
mod ground;
mod pairs;
mod refine;
mod rotation;
pub use rotation::{CameraOrientation, RotationSequence};
mod seed;
#[cfg(test)]
pub(crate) mod tests;

use super::{trajectories::PointTracks, PointMatch};
use glam::{DMat3, DVec2, DVec3};
pub use ground::GroundPlane;
use mondrian_core::TimelineTime;
use std::ops::Range;
use thiserror::Error;

const MAX_BATCHES: usize = 16;
const MAX_SHOTS: usize = 64;
const MAX_SLOTS: usize = 1_000_000;
const MIN_POINTS: usize = 12;
const MAX_ERROR: f64 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CameraSolveError {
    #[error("invalid pinhole calibration for the tracking raster")]
    Calibration,
    #[error("camera tracking requires aligned observations and ordered interior cut indices")]
    Alignment,
    #[error("camera analysis exceeds the bounded observation or shot count")]
    Budget,
    #[error("camera analysis canceled")]
    Canceled,
}

type Result<T> = std::result::Result<T, CameraSolveError>;

/// Continuous pixel coordinates measured from the outside edge of the
/// tracking raster. The first pixel center is (0.5, 0.5).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraIntrinsics {
    raster: [u32; 2],
    focal: DVec2,
    center: DVec2,
}

impl CameraIntrinsics {
    pub fn new(raster: [u32; 2], focal: [f64; 2], principal: [f64; 2]) -> Result<Self> {
        let [width, height] = raster.map(f64::from);
        let focal = DVec2::from_array(focal);
        let center = DVec2::from_array(principal);
        let size = DVec2::new(width, height);
        // Original aperture metadata can be larger than a tracking proxy.
        // The solve validates analysis lenses against the measured raster.
        if raster.contains(&0)
            || !focal.is_finite()
            || !center.is_finite()
            || (focal / size).min_element() < 0.01
            || (focal / size).max_element() > 100.
            || (center / size - DVec2::splat(0.5)).abs().max_element() > 1.
        {
            return Err(CameraSolveError::Calibration);
        }
        Ok(Self { raster, focal, center })
    }

    /// Ratio is display width / display height of one analysis pixel,
    /// including any non-uniform scaling from the source raster.
    pub fn from_horizontal_fov(raster: [u32; 2], degrees: f64, ratio: f64) -> Result<Self> {
        Self::from_source_crop(
            raster,
            [0., 0., f64::from(raster[0]), f64::from(raster[1])],
            raster,
            degrees,
            ratio,
        )
    }

    /// Bind a centered full-source lens to an axis-aligned crop resampled
    /// onto the analysis raster. Crop edges are (left, top, right, bottom)
    /// before proxy scaling. Never reinterpret a cropped FOV as a full FOV.
    pub fn from_source_crop(
        source: [u32; 2],
        crop: [f64; 4],
        raster: [u32; 2],
        horizontal_degrees: f64,
        source_pixel_aspect: f64,
    ) -> Result<Self> {
        let [l, t, r, b] = crop;
        let [w, h] = source.map(f64::from);
        if !(0. <= l
            && l < r
            && r <= w
            && 0. <= t
            && t < b
            && b <= h
            && horizontal_degrees > 0.
            && horizontal_degrees < 180.)
        {
            return Err(CameraSolveError::Calibration);
        }
        let scale = DVec2::from_array(raster.map(f64::from)) / DVec2::new(r - l, b - t);
        let fx = w * 0.5 / (horizontal_degrees.to_radians() * 0.5).tan();
        let focal = DVec2::new(fx, fx * source_pixel_aspect) * scale;
        let center = DVec2::new(w * 0.5 - l, h * 0.5 - t) * scale;
        Self::new(raster, focal.to_array(), center.to_array())
    }

    pub fn raster(self) -> [u32; 2] {
        self.raster
    }
    pub fn focal_pixels(self) -> [f64; 2] {
        self.focal.to_array()
    }
    pub fn principal_pixels(self) -> [f64; 2] {
        self.center.to_array()
    }

    fn size(self) -> DVec2 {
        DVec2::from_array(self.raster.map(f64::from))
    }
    fn ray(self, pixel: DVec2) -> DVec3 {
        ((pixel - self.center) / self.focal).extend(1.)
    }
    fn project(self, p: DVec3) -> Option<DVec2> {
        if !p.is_finite() || p.z <= 1e-8 {
            return None;
        }
        let xy = self.center + self.focal * (p.truncate() / p.z);
        xy.is_finite().then_some(xy)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Pose {
    r: DMat3,
    t: DVec3,
}

impl Pose {
    const ORIGIN: Self = Self { r: DMat3::IDENTITY, t: DVec3::ZERO };
    fn local(self, p: DVec3) -> DVec3 {
        self.r * p + self.t
    }
    fn center(self) -> DVec3 {
        self.r.transpose() * -self.t
    }
}

/// Translations and point positions share the same arbitrary baseline unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SolvedCamera {
    pub time: TimelineTime,
    pub intrinsics: CameraIntrinsics,
    pub quality: CameraQuality,
    pose: Pose,
}

impl SolvedCamera {
    pub fn center(&self) -> [f64; 3] {
        self.pose.center().to_array()
    }

    /// Row-major [R | t], X right, Y down, Z forward.
    pub fn world_to_camera(&self) -> [[f64; 4]; 3] {
        std::array::from_fn(|i| self.pose.r.row(i).extend(self.pose.t[i]).to_array())
    }

    /// Project to normalized full-image coordinates, preserving off-frame values.
    pub fn project(&self, world: [f64; 3]) -> Option<[f64; 2]> {
        let pixel = self.intrinsics.project(self.pose.local(DVec3::from_array(world)))?;
        Some((pixel / self.intrinsics.size()).to_array())
    }

    pub fn orientation(&self) -> CameraOrientation {
        CameraOrientation {
            time: self.time,
            intrinsics: self.intrinsics,
            quality: self.quality,
            rotation: self.pose.r,
        }
    }

    pub fn world_ray(&self, uv: [f64; 2]) -> Option<[f64; 3]> {
        self.orientation().world_ray(uv)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraQuality {
    pub observations: usize,
    pub inliers: usize,
    pub rms_pixels: f64,
    pub maximum_pixels: f64,
}

/// Identity is stable for the ordered input batches, including rejected tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TrackId {
    pub batch: usize,
    pub point: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Landmark {
    pub id: TrackId,
    pub position: [f64; 3],
    pub inlier_views: usize,
    pub rms_pixels: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconstructionScale {
    /// Distance from the first camera to the indexed camera in this shot is one.
    Relative { unit_baseline_frame: usize },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reconstruction {
    pub cameras: Box<[SolvedCamera]>,
    pub points: Box<[Landmark]>,
    pub scale: ReconstructionScale,
    pub median_parallax_degrees: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Degeneracy {
    InsufficientTracks,
    /// Pure rotation, planar motion and negligible baselines do not
    /// independently constrain a general, calibrated 3D reconstruction.
    UnobservableDepth,
    NoConsensus,
    /// Index in the original sequence, never a generated or held pose.
    UnsupportedFrame(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CameraShot<T = Reconstruction> {
    pub frames: Range<usize>,
    pub reconstruction: std::result::Result<T, Degeneracy>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CameraSolve<T = Reconstruction> {
    pub shots: Box<[CameraShot<T>]>,
}

struct Input<'a> {
    tracks: &'a [PointTracks],
    lenses: &'a [CameraIntrinsics],
}

#[derive(Clone, Copy)]
struct Measurement {
    pixel: DVec2,
    weight: f64,
}

impl Input<'_> {
    fn measure(&self, id: TrackId, frame: usize) -> Option<Measurement> {
        let PointMatch::Tracked { position, confidence, round_trip_error_px } =
            self.tracks[id.batch].samples()[frame].observations[id.point]
        else {
            return None;
        };
        if confidence < 0.35 || round_trip_error_px > 1.5 {
            return None;
        }
        Some(Measurement {
            pixel: DVec2::from_array(position.map(f64::from)) * self.lenses[frame].size(),
            weight: f64::from(confidence) / (1. + f64::from(round_trip_error_px).powi(2)),
        })
    }
    fn ids(&self) -> impl Iterator<Item = TrackId> + '_ {
        self.tracks.iter().enumerate().flat_map(|(batch, t)| {
            (0..t.samples()[0].observations.len()).map(move |point| TrackId { batch, point })
        })
    }
}

fn check(cancel: &mut impl FnMut() -> bool) -> Result<()> {
    if cancel() {
        Err(CameraSolveError::Canceled)
    } else {
        Ok(())
    }
}

impl CameraSolve {
    /// All batches must come from the same shot source, revision, orientation
    /// and analysis grid. Each cut names the first sample of the next shot.
    /// Missing geometry is reported per shot. Input errors and cancellation
    /// invalidate the whole job.
    pub fn solve(
        batches: &[PointTracks],
        intrinsics: &[CameraIntrinsics],
        cuts: &[usize],
        cancel: impl FnMut() -> bool,
    ) -> Result<Self> {
        Self::per_shot(
            batches,
            intrinsics,
            cuts,
            cancel,
            |input, frames, cancel| match seed::initialize(input, frames.clone(), cancel)? {
                Ok(pair) => refine::solve(input, frames, pair, cancel),
                Err(reason) => Ok(Err(reason)),
            },
        )
    }

    /// Explicit camera-at-a-fixed-center model. It has no point cloud,
    /// ground or translation and never substitutes for failed 3D evidence.
    pub fn rotation_only(
        batches: &[PointTracks],
        intrinsics: &[CameraIntrinsics],
        cuts: &[usize],
        cancel: impl FnMut() -> bool,
    ) -> Result<CameraSolve<RotationSequence>> {
        CameraSolve::per_shot(batches, intrinsics, cuts, cancel, rotation::solve)
    }
}

impl<T> CameraSolve<T> {
    fn per_shot<C: FnMut() -> bool>(
        batches: &[PointTracks],
        intrinsics: &[CameraIntrinsics],
        cuts: &[usize],
        mut cancel: C,
        mut solve: impl FnMut(
            &Input<'_>,
            Range<usize>,
            &mut C,
        ) -> Result<std::result::Result<T, Degeneracy>>,
    ) -> Result<Self> {
        check(&mut cancel)?;
        let first = batches.first().ok_or(CameraSolveError::Alignment)?;
        let n = first.samples().len();
        if batches.len() > MAX_BATCHES || cuts.len() >= MAX_SHOTS {
            return Err(CameraSolveError::Budget);
        }
        if intrinsics.len() != n
            || cuts.iter().any(|&i| i == 0 || i >= n)
            || cuts.windows(2).any(|p| p[0] >= p[1])
        {
            return Err(CameraSolveError::Alignment);
        }
        if intrinsics.iter().any(|k| k.raster != first.raster()) {
            return Err(CameraSolveError::Calibration);
        }
        let mut slots = 0;
        for t in batches {
            check(&mut cancel)?;
            if t.raster() != first.raster()
                || t.samples().len() != n
                || t.samples().iter().zip(first.samples()).any(|(a, b)| a.time != b.time)
            {
                return Err(CameraSolveError::Alignment);
            }
            slots += n * t.samples()[0].observations.len();
        }
        if slots > MAX_SLOTS {
            return Err(CameraSolveError::Budget);
        }
        let input = Input { tracks: batches, lenses: intrinsics };
        let mut shots = Vec::with_capacity(cuts.len() + 1);
        let mut start = 0;
        for end in cuts.iter().copied().chain(std::iter::once(n)) {
            check(&mut cancel)?;
            let frames = start..end;
            let reconstruction = solve(&input, frames.clone(), &mut cancel)?;
            shots.push(CameraShot { frames, reconstruction });
            start = end;
        }
        check(&mut cancel)?;
        Ok(Self { shots: shots.into_boxed_slice() })
    }
}
