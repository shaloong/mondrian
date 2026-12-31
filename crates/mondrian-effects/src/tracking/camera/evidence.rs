//! Compact checked scene data. Save measured pixels and shot-local world
//! points once; all projected pixels and planar targets are recomputed.
use super::{
    request::invalid, CameraIntrinsics, CameraMethod, CameraRequest, CameraSolve, CameraSolveError,
    GroundPlane, Input, ReconstructionScale, TrackId, MAX_ERROR, MAX_FEATURES, MAX_SHOTS,
    MIN_POINTS,
};
use crate::tracking::{bounds, proxy::check, trajectories::PointTracks, TrackingError};
use glam::{DQuat, DVec2, DVec3};
use mondrian_core::{ResolvedPictureGeometry, TimelineTime, WorkingColorSpace};
use serde::{Deserialize, Deserializer, Serialize};
use std::mem::size_of_val;

type Result<T> = std::result::Result<T, TrackingError>;
type Reference = (u8, [f64; 3]);
type Reading = (u8, [f32; 2]);

fn features<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Box<[T]>, D::Error> {
    bounds::slice(d, 6..=MAX_FEATURES)
}
fn shots<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Box<[Shot]>, D::Error> {
    bounds::slice(d, 1..=MAX_SHOTS)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Shot {
    first: usize,
    unit_baseline: Option<usize>,
    #[serde(deserialize_with = "features")]
    reference: Box<[Reference]>,
    #[serde(skip)]
    ground: Option<GroundPlane>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraFrame {
    time: TimelineTime,
    orientation: [f64; 4],
    position: Option<[f64; 3]>,
    #[serde(deserialize_with = "features")]
    samples: Box<[Reading]>,
}

impl CameraFrame {
    pub fn time(&self) -> TimelineTime {
        self.time
    }
    /// Unit world-to-camera quaternion, XYZW. Right, down, forward.
    pub fn orientation(&self) -> [f64; 4] {
        self.orientation
    }
    /// None in the direction-only model.
    pub fn position(&self) -> Option<[f64; 3]> {
        self.position
    }
    fn local(&self, point: DVec3) -> DVec3 {
        DQuat::from_array(self.orientation)
            * (point - DVec3::from_array(self.position.unwrap_or([0.; 3])))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraMarker {
    pub slot: u8,
    pub measured: [f64; 2],
    pub projected: [f64; 2],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    request: CameraRequest,
    raster: [u32; 2],
    focal: [f64; 2],
    space: WorkingColorSpace,
    #[serde(deserialize_with = "shots")]
    shots: Box<[Shot]>,
    #[serde(deserialize_with = "bounds::frames")]
    frames: Box<[CameraFrame]>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Wire")]
pub struct CameraAnalysis(Wire);

impl CameraAnalysis {
    pub fn frames(&self) -> &[CameraFrame] {
        &self.0.frames
    }
    pub fn request(&self) -> &CameraRequest {
        &self.0.request
    }
    pub fn raster(&self) -> [u32; 2] {
        self.0.raster
    }
    pub fn working_space(&self) -> WorkingColorSpace {
        self.0.space
    }
    pub fn heap_bytes(&self) -> usize {
        size_of_val(self.frames())
            + size_of_val(self.0.shots.as_ref())
            + self.frames().iter().map(|v| size_of_val(v.samples.as_ref())).sum::<usize>()
            + self.0.shots.iter().map(|s| size_of_val(s.reference.as_ref())).sum::<usize>()
    }
    pub fn validate_picture(&self, picture: ResolvedPictureGeometry) -> Result<()> {
        let f = self.request().lens(picture, self.raster())?.focal_pixels();
        if f.iter().zip(self.0.focal).any(|(a, b)| (a - b).abs() > 1e-10 * a.abs()) {
            return Err(invalid("camera calibration does not match source aperture"));
        }
        Ok(())
    }
    /// Select only existing measurements. Source playback owns the half-open
    /// clip range and the last frame's subframe tail.
    pub fn frame_index(&self, time: TimelineTime) -> Option<usize> {
        self.frames().partition_point(|p| p.time <= time).checked_sub(1)
    }
    fn shot(&self, index: usize) -> Option<&Shot> {
        self.frames().get(index)?;
        self.0
            .shots
            .get(self.0.shots.partition_point(|s| s.first <= index).checked_sub(1)?)
    }
    pub fn starts_shot(&self, index: usize) -> bool {
        self.shot(index).is_some_and(|s| s.first == index)
    }
    pub fn ground(&self, index: usize) -> Option<GroundPlane> {
        self.shot(index)?.ground
    }
    pub fn markers(&self, index: usize) -> Option<Vec<CameraMarker>> {
        let row = self.frames().get(index)?;
        let shot = self.shot(index)?;
        let lens = self.0.lens().ok()?;
        row.samples
            .iter()
            .map(|&(id, xy)| {
                let k = shot.reference.binary_search_by_key(&id, |r| r.0).ok()?;
                let p = lens.project(row.local(DVec3::from_array(shot.reference[k].1)))?;
                Some(CameraMarker {
                    slot: id,
                    measured: xy.map(f64::from),
                    projected: (p / lens.size()).to_array(),
                })
            })
            .collect()
    }
    /// The explicit ground origin, or the robust center of projected evidence.
    pub fn target(&self, index: usize) -> Option<[f64; 2]> {
        let frame = self.frames().get(index)?;
        let lens = self.0.lens().ok()?;
        if let Some(g) = self.ground(index) {
            return Some(
                (lens.project(frame.local(DVec3::from_array(g.origin)))? / lens.size()).to_array(),
            );
        }
        let points = self.markers(index)?;
        Some(std::array::from_fn(|i| {
            let mut v: Vec<_> = points.iter().map(|p| p.projected[i]).collect();
            super::algebra::median(&mut v)
        }))
    }
}

impl Wire {
    fn lens(&self) -> Result<CameraIntrinsics> {
        CameraIntrinsics::new(
            self.raster,
            self.focal,
            self.raster.map(|n| f64::from(n) * 0.5),
        )
        .map_err(invalid)
    }
}

fn minimum(request: CameraRequest) -> usize {
    if request.method == CameraMethod::Rotation {
        6
    } else {
        8
    }
}

impl TryFrom<Wire> for CameraAnalysis {
    type Error = TrackingError;
    fn try_from(mut w: Wire) -> Result<Self> {
        w.request.validate(w.frames.len())?;
        let lens = w.lens()?;
        let rotation = w.request.method == CameraMethod::Rotation;
        let fail = || invalid("inconsistent camera evidence");
        if !bounds::valid_raster(w.raster)
            || w.shots.is_empty()
            || w.shots[0].first != 0
            || w.frames.windows(2).any(|p| p[0].time >= p[1].time)
        {
            return Err(fail());
        }
        for k in 0..w.shots.len() {
            let end = w.shots.get(k + 1).map_or(w.frames.len(), |s| s.first);
            let shot = &mut w.shots[k];
            let rows = w.frames.get(shot.first..end).ok_or_else(fail)?;
            if rows.len() < 2
                || shot.reference.len() < if rotation { 6 } else { MIN_POINTS }
                || shot.reference.len() > w.request.features()
                || shot.reference.windows(2).any(|p| p[0].0 >= p[1].0)
                || shot.reference.iter().any(|&(id, p)| {
                    usize::from(id) >= w.request.features()
                        || !DVec3::from_array(p).is_finite()
                        || p[2] <= 0.
                        || (rotation && p[2] != 1.)
                })
                || rows[0].samples.len() != shot.reference.len()
                || rows[0].orientation != DQuat::IDENTITY.to_array()
                || (!rotation && rows[0].position != Some([0.; 3]))
            {
                return Err(fail());
            }
            match (rotation, shot.unit_baseline) {
                (true, None) => {}
                (false, Some(j)) if j > 0 => {
                    let other = rows.get(j).ok_or_else(fail)?;
                    let c = DVec3::from_array(other.position.ok_or_else(fail)?);
                    if (c.length() - 1.).abs() >= 1e-8
                        || other.samples.len() != shot.reference.len()
                    {
                        return Err(fail());
                    }
                    let mut parallax = Vec::with_capacity(shot.reference.len());
                    for (_, p) in &shot.reference {
                        let p = DVec3::from_array(*p);
                        let a = p.try_normalize().ok_or_else(fail)?;
                        let b = (p - c).try_normalize().ok_or_else(fail)?;
                        parallax.push(a.cross(b).length());
                    }
                    // A listed unit baseline alone does not prove finite depth.
                    if super::algebra::median(&mut parallax) < 0.01 {
                        return Err(fail());
                    }
                }
                _ => return Err(fail()),
            }
            let mut previous = u64::MAX;
            let mut common = u64::MAX;
            for row in rows {
                if row.position.is_some() == rotation
                    || row.position.is_some_and(|p| !DVec3::from_array(p).is_finite())
                    || !DQuat::from_array(row.orientation).is_finite()
                    || (DQuat::from_array(row.orientation).length_squared() - 1.).abs() > 1e-8
                    || row.samples.len() < minimum(w.request)
                    || row.samples.windows(2).any(|p| p[0].0 >= p[1].0)
                {
                    return Err(fail());
                }
                let mut mask = 0u64;
                let mut sum = 0.;
                for &(id, uv) in &row.samples {
                    let i =
                        shot.reference.binary_search_by_key(&id, |p| p.0).map_err(|_| fail())?;
                    if uv.iter().any(|v| !(0.0..=1.0).contains(v)) {
                        return Err(fail());
                    }
                    let local = row.local(DVec3::from_array(shot.reference[i].1));
                    let point = lens.project(local).ok_or_else(fail)?;
                    let error = point.distance(DVec2::from_array(uv.map(f64::from)) * lens.size());
                    if error > MAX_ERROR + 1e-8 {
                        return Err(fail());
                    }
                    mask |= 1 << id;
                    sum += error * error;
                }
                let limit = match w.request.method {
                    CameraMethod::Strict => 0.5,
                    CameraMethod::Rotation => 1.,
                    _ => 1.25,
                };
                if sum > (limit * limit + 1e-8) * row.samples.len() as f64
                    || (previous & mask).count_ones() < minimum(w.request) as u32
                    || w.request.auto_delete && row.samples.len() != shot.reference.len()
                {
                    return Err(fail());
                }
                previous = mask;
                common &= mask;
            }
            if w.request.method == CameraMethod::Continuous
                && common.count_ones() < MIN_POINTS as u32
            {
                return Err(invalid(
                    "insufficient tracks visible through the entire shot",
                ));
            }
            if w.request.method == CameraMethod::Ground {
                shot.ground = Some(
                    ground(shot, lens)
                        .ok_or_else(|| invalid("no supported lower-frame ground plane"))?,
                );
            }
        }
        Ok(Self(w))
    }
}

// Ground is requested explicitly. Require a lower-frame planar consensus
// and a normal facing upward rather than claiming an arbitrary wall is ground.
fn ground(shot: &Shot, lens: CameraIntrinsics) -> Option<GroundPlane> {
    let mut points = Vec::new();

    let mut depth = Vec::new();
    for &(_, position) in &shot.reference {
        let p = DVec3::from_array(position);
        if lens.project(p)?.y < lens.size().y * 0.55 {
            continue;
        }
        depth.push(position[2]);
        points.push(p);
    }
    if points.len() < 6 {
        return None;
    }
    let plane = super::ground::estimate(&points, super::algebra::median(&mut depth) * 0.01)?;
    (plane.normal[1] < -0.65 && plane.inliers >= 6).then_some(plane)
}

pub(super) struct Builder {
    request: CameraRequest,
    lens: CameraIntrinsics,
    space: WorkingColorSpace,
    shots: Vec<Shot>,
    frames: Vec<CameraFrame>,
}

fn solve_error(error: CameraSolveError) -> TrackingError {
    match error {
        CameraSolveError::Canceled => TrackingError::Canceled,
        other => invalid(other),
    }
}

fn slot(id: TrackId) -> u8 {
    (id.batch * bounds::MAX_POINTS + id.point) as u8
}
fn track(id: u8) -> TrackId {
    TrackId {
        batch: usize::from(id) / bounds::MAX_POINTS,
        point: usize::from(id) % bounds::MAX_POINTS,
    }
}

impl Builder {
    pub(super) fn new(
        request: CameraRequest,
        lens: CameraIntrinsics,
        space: WorkingColorSpace,
    ) -> Self {
        Self {
            request,
            lens,
            space,
            shots: Vec::new(),
            frames: Vec::new(),
        }
    }

    pub(super) fn push(
        &mut self,
        tracks: &[PointTracks],
        cancel: &mut impl FnMut() -> bool,
    ) -> Result<()> {
        let n = tracks[0].samples().len();
        let lenses = vec![self.lens; n];
        let input = Input { tracks, lenses: &lenses };
        let first = self.frames.len();
        let rejected = |reason| {
            invalid(format!(
                "camera segment at sample {first} is unsupported: {reason:?}"
            ))
        };
        let mut reference: Vec<Reference>;
        let poses: Vec<_>;
        let baseline;
        if self.request.method == CameraMethod::Rotation {
            let solved = CameraSolve::rotation_only(tracks, &lenses, &[], &mut *cancel)
                .map_err(solve_error)?;
            let r = solved.shots[0].reconstruction.as_ref().map_err(rejected)?;
            reference = input
                .ids()
                .filter_map(|id| {
                    let m = input.measure(id, 0)?;
                    Some((slot(id), self.lens.ray(m.pixel).to_array()))
                })
                .collect();
            baseline = None;
            poses = r.orientations.iter().map(|p| (p.time, p.rotation, None)).collect();
        } else {
            let solved =
                CameraSolve::solve(tracks, &lenses, &[], &mut *cancel).map_err(solve_error)?;
            let r = solved.shots[0].reconstruction.as_ref().map_err(rejected)?;
            reference = r.points.iter().map(|p| (slot(p.id), p.position)).collect();
            let ReconstructionScale::Relative { unit_baseline_frame } = r.scale;
            baseline = Some(unit_baseline_frame);
            poses = r.cameras.iter().map(|p| (p.time, p.pose.r, Some(p.center()))).collect();
        }
        reference.sort_by_key(|p| p.0);
        let mut shared = u64::MAX;
        for (i, (time, r, position)) in poses.into_iter().enumerate() {
            check(cancel)?;
            let orientation = DQuat::from_mat3(&r).normalize().to_array();
            let mut samples = Vec::with_capacity(reference.len());
            let mut mask = 0u64;
            for &(id, p) in &reference {
                let Some(m) = input.measure(track(id), i) else {
                    continue;
                };
                let v = r * (DVec3::from_array(p) - DVec3::from_array(position.unwrap_or([0.; 3])));
                if self.lens.project(v).is_some_and(|q| q.distance(m.pixel) <= MAX_ERROR) {
                    mask |= 1 << id;
                    samples.push((id, (m.pixel / self.lens.size()).as_vec2().to_array()));
                }
            }
            shared &= mask;
            self.frames.push(CameraFrame {
                time,
                orientation,
                position,
                samples: samples.into_boxed_slice(),
            });
        }
        if self.request.auto_delete {
            reference.retain(|p| shared & (1 << p.0) != 0);
            for frame in &mut self.frames[first..] {
                check(cancel)?;
                frame.samples =
                    frame.samples.iter().copied().filter(|p| shared & (1 << p.0) != 0).collect();
            }
        }
        self.shots.push(Shot {
            first,
            reference: reference.into_boxed_slice(),
            unit_baseline: baseline,
            ground: None,
        });
        Ok(())
    }

    pub(super) fn finish(self) -> Result<CameraAnalysis> {
        CameraAnalysis::try_from(Wire {
            request: self.request,
            raster: self.lens.raster(),
            focal: self.lens.focal_pixels(),
            space: self.space,
            shots: self.shots.into_boxed_slice(),
            frames: self.frames.into_boxed_slice(),
        })
    }
}
