//! One active perspective camera per sequence. Hand-keyed Euler channels
//! preserve authored turns. Measured shots use shortest-arc rotation between
//! adjacent solutions and never interpolate across cuts.
use glam::{DMat3, DQuat};
use mondrian_core::{
    AuthoringFootprint, AuthoringFootprintCollector, AuthoringFootprintError, AuthoringList,
    MondrianError, Result, TimelineTime,
};
use serde::de::{Error as _, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

pub const MAX_CAMERA_SAMPLES: usize = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GroundPlane {
    pub origin: [f64; 3],
    pub normal: [f64; 3],
}

/// Camera space is X right, Y down, positive Z forward. Orientation is the
/// world-to-camera unit quaternion in XYZW order. Position and plane retain
/// the solver's relative units and are absent when not observable.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneCameraSample {
    pub time: TimelineTime,
    pub horizontal_fov: f64,
    pub orientation: [f64; 4],
    pub position: Option<[f64; 3]>,
    pub ground: Option<GroundPlane>,
    pub start_of_shot: bool,
}

fn unit<const N: usize>(v: [f64; N]) -> bool {
    (v.iter().map(|x| x * x).sum::<f64>() - 1.).abs() < 1e-6
}
fn valid_fov(angle: f64) -> bool {
    (0.01..=179.99).contains(&angle)
}
impl SceneCameraSample {
    fn valid(&self) -> bool {
        valid_fov(self.horizontal_fov)
            && unit(self.orientation)
            && self.position.is_none_or(|p| p.into_iter().all(f64::is_finite))
            && self.ground.is_none_or(|plane| {
                plane.origin.into_iter().all(f64::is_finite) && unit(plane.normal)
            })
    }
    /// Row-major camera-to-world rotation for direction consumers.
    pub fn world_from_camera(self) -> [[f64; 3]; 3] {
        // Rows of the inverse rotation are columns of this rotation.
        DMat3::from_quat(DQuat::from_array(self.orientation).normalize()).to_cols_array_2d()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CameraPose {
    pub yaw: f64,
    pub pitch: f64,
    pub roll: f64,
    pub horizontal_fov: f64,
}
impl Default for CameraPose {
    fn default() -> Self {
        Self { yaw: 0., pitch: 0., roll: 0., horizontal_fov: 90. }
    }
}
impl CameraPose {
    pub fn valid(&self) -> bool {
        [self.yaw, self.pitch, self.roll].into_iter().all(|angle| angle.abs() <= 1e6)
            && valid_fov(self.horizontal_fov)
    }
    fn sample(self, time: TimelineTime) -> SceneCameraSample {
        let radians = |v: f64| (v % 360.).to_radians();
        let orientation = DQuat::from_rotation_y(radians(self.yaw))
            * DQuat::from_rotation_x(radians(-self.pitch))
            * DQuat::from_rotation_z(radians(self.roll));
        SceneCameraSample {
            time,
            horizontal_fov: self.horizontal_fov,
            orientation: orientation.conjugate().to_array(),
            position: None,
            ground: None,
            start_of_shot: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct CameraKey {
    time: TimelineTime,
    pose: CameraPose,
}

fn invalid(reason: &str) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "scene_camera".into(),
        reason: reason.into(),
    }
}

trait Timed: Copy {
    fn time(self) -> TimelineTime;
    fn accepts(self, first: bool) -> bool;
}
impl Timed for CameraKey {
    fn time(self) -> TimelineTime {
        self.time
    }
    fn accepts(self, _: bool) -> bool {
        self.pose.valid()
    }
}
impl Timed for SceneCameraSample {
    fn time(self) -> TimelineTime {
        self.time
    }
    fn accepts(self, first: bool) -> bool {
        self.valid() && (!first || self.start_of_shot)
    }
}
fn push<T: Timed>(items: &mut Vec<T>, value: T) -> Result<()> {
    if items.len() >= MAX_CAMERA_SAMPLES
        || !value.accepts(items.is_empty())
        || items.last().is_some_and(|v| v.time() >= value.time())
    {
        return Err(invalid(
            "Camera keys must be bounded, finite and in strict sequence time order",
        ));
    }
    items
        .try_reserve(1)
        .map_err(|_| invalid("Camera samples exceed available memory"))?;
    items.push(value);
    Ok(())
}

fn bounded<'de, D: Deserializer<'de>, T: Timed + Deserialize<'de>>(
    d: D,
) -> std::result::Result<AuthoringList<T>, D::Error> {
    struct Keys<T>(std::marker::PhantomData<T>);
    impl<'de, T: Timed + Deserialize<'de>> Visitor<'de> for Keys<T> {
        type Value = AuthoringList<T>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a bounded sequence of ordered camera keys")
        }
        fn visit_seq<A: SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            if seq.size_hint().is_some_and(|n| n > MAX_CAMERA_SAMPLES) {
                return Err(A::Error::custom("too many camera keys"));
            }
            let mut keys = Vec::new();
            while let Some(key) = seq.next_element()? {
                push(&mut keys, key).map_err(A::Error::custom)?;
            }
            Ok(keys.into())
        }
    }
    d.deserialize_seq(Keys(std::marker::PhantomData))
}

#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
struct CameraContents {
    pose: CameraPose,
    #[serde(deserialize_with = "bounded")]
    keys: AuthoringList<CameraKey>,
    #[serde(deserialize_with = "bounded")]
    samples: AuthoringList<SceneCameraSample>,
}

/// Immutable-by-default, shared between the author, undo snapshots and
/// prepared renders. Empty solved data selects the manual track.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SceneCamera(#[serde(deserialize_with = "validate_contents")] CameraContents);

fn validate_contents<'de, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<CameraContents, D::Error> {
    let c = CameraContents::deserialize(d)?;
    if !c.pose.valid() || (!c.keys.is_empty() && !c.samples.is_empty()) {
        return Err(D::Error::custom("Invalid active camera track"));
    }
    Ok(c)
}

fn segment<T: Timed>(track: &[T], time: TimelineTime) -> Option<(T, T, f64)> {
    let index = track.partition_point(|item| item.time() <= time);
    let a = *track.get(index.saturating_sub(1))?;
    let b = *track.get(index).unwrap_or(&a);
    let t = if a.time() == b.time() {
        0.
    } else {
        time.distance_from_f64(a.time()) / b.time().distance_from_f64(a.time())
    };
    Some((a, b, t))
}
fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a * (1. - t) + b * t
}
impl SceneCamera {
    pub fn is_default(&self) -> bool {
        self.0.keys.is_empty() && self.0.samples.is_empty() && self.0.pose == CameraPose::default()
    }
    pub fn is_solved(&self) -> bool {
        !self.0.samples.is_empty()
    }
    pub fn sample_count(&self) -> usize {
        self.0.samples.len().max(self.0.keys.len())
    }
    pub fn from_samples(samples: impl IntoIterator<Item = SceneCameraSample>) -> Result<Self> {
        let mut frames = Vec::new();
        for sample in samples {
            push(&mut frames, sample)?;
        }
        if frames.is_empty() {
            return Err(invalid("An empty camera solve has no active pose"));
        }
        Ok(Self(CameraContents {
            samples: frames.into(),
            ..Default::default()
        }))
    }
    pub fn manual_pose(&self, time: TimelineTime) -> CameraPose {
        let Some((a, b, t)) = segment(&self.0.keys, time) else {
            return self.0.pose;
        };
        let (a, b) = (a.pose, b.pose);
        CameraPose {
            yaw: lerp(a.yaw, b.yaw, t),
            pitch: lerp(a.pitch, b.pitch, t),
            roll: lerp(a.roll, b.roll, t),
            horizontal_fov: lerp(a.horizontal_fov, b.horizontal_fov, t),
        }
    }
    pub fn has_key(&self, time: TimelineTime) -> bool {
        self.0.keys.binary_search_by_key(&time, |key| key.time).is_ok()
    }
    /// Edit a static pose or insert/update a complete four-channel key.
    /// Editing a solved trajectory requires an explicit reset by its owner.
    pub fn set_manual_pose(&mut self, time: Option<TimelineTime>, pose: CameraPose) -> Result<()> {
        if self.is_solved() || !pose.valid() {
            return Err(invalid("Invalid manual camera edit"));
        }
        if let Some(time) = time {
            match self.0.keys.binary_search_by_key(&time, |key| key.time) {
                Ok(index) => self.0.keys[index].pose = pose,
                Err(index) if self.0.keys.len() < MAX_CAMERA_SAMPLES => {
                    self.0.keys.insert(index, CameraKey { time, pose })
                }
                Err(_) => return Err(invalid("Camera key count exceeds the supported limit")),
            }
        } else if self.0.keys.is_empty() {
            self.0.pose = pose
        } else {
            return Err(invalid(
                "Animated cameras must be edited at an explicit time",
            ));
        }
        Ok(())
    }
    pub fn remove_key(&mut self, time: TimelineTime) -> bool {
        let Ok(index) = self.0.keys.binary_search_by_key(&time, |key| key.time) else {
            return false;
        };
        let removed = self.0.keys.remove(index);
        if self.0.keys.is_empty() {
            self.0.pose = removed.pose
        }
        true
    }
    pub fn sample_at(&self, time: TimelineTime) -> SceneCameraSample {
        let Some((a, b, t)) = segment(&self.0.samples, time) else {
            return self.manual_pose(time).sample(time);
        };
        if t == 0. || b.start_of_shot {
            return SceneCameraSample {
                time,
                start_of_shot: a.start_of_shot && time == a.time,
                ..a
            };
        }
        let q = |v| DQuat::from_array(v).normalize();
        SceneCameraSample {
            time,
            start_of_shot: false,
            orientation: q(a.orientation).slerp(q(b.orientation), t).normalize().to_array(),
            position: a
                .position
                .zip(b.position)
                .map(|(p, r)| std::array::from_fn(|i| lerp(p[i], r[i], t))),
            ground: a.ground,
            horizontal_fov: lerp(a.horizontal_fov, b.horizontal_fov, t),
        }
    }
}
impl AuthoringFootprint for SceneCamera {
    fn collect_authoring_footprint(
        &self,
        c: &mut AuthoringFootprintCollector,
    ) -> std::result::Result<(), AuthoringFootprintError> {
        c.collect(&self.0.keys)?;
        c.collect(&self.0.samples)
    }
}
impl AuthoringFootprint for CameraKey {
    fn collect_authoring_footprint(
        &self,
        _: &mut AuthoringFootprintCollector,
    ) -> std::result::Result<(), AuthoringFootprintError> {
        Ok(())
    }
}
impl AuthoringFootprint for SceneCameraSample {
    fn collect_authoring_footprint(
        &self,
        _: &mut AuthoringFootprintCollector,
    ) -> std::result::Result<(), AuthoringFootprintError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
