//! Controls which change the measured evidence. Overlay and warnings are
//! presentation controls and cannot invalidate a calibrated camera.
use super::CameraIntrinsics;
use crate::{
    tracking::{bounds::MAX_TRACK_FRAMES, motion::Controls, PointTrackingSettings, TrackingError},
    EffectNode, EffectType,
};
use mondrian_core::ResolvedPictureGeometry;
use serde::{Deserialize, Serialize};

pub(super) fn invalid(reason: impl ToString) -> TrackingError {
    TrackingError::InvalidSettings(reason.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShotType {
    Standard,
    Slow,
    Fast,
    Handheld,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraMethod {
    Perspective,
    Strict,
    Ground,
    Continuous,
    Rotation,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraRequest {
    pub shot_type: ShotType,
    /// Horizontal angle of the full encoded aperture, in degrees.
    pub horizontal_fov: f32,
    pub method: CameraMethod,
    pub detailed: bool,
    pub auto_delete: bool,
}

impl CameraRequest {
    pub fn from_effect(effect: &EffectNode) -> Result<Self, TrackingError> {
        if effect.effect_type != EffectType::CameraTracker {
            return Err(invalid("expected a camera tracker"));
        }
        let c = Controls(effect);
        let shot_type = match c.key("shot_type")? {
            "standard" => ShotType::Standard,
            "slow" => ShotType::Slow,
            "fast" => ShotType::Fast,
            "handheld" => ShotType::Handheld,
            _ => return Err(invalid("unknown camera shot type")),
        };
        let method = match c.key("solve_method")? {
            "perspective" => CameraMethod::Perspective,
            "strict" => CameraMethod::Strict,
            "ground" => CameraMethod::Ground,
            "continuous" => CameraMethod::Continuous,
            "rotation" => CameraMethod::Rotation,
            _ => return Err(invalid("unknown camera solve method")),
        };
        Ok(Self {
            shot_type,
            method,
            horizontal_fov: c.float("horizontal_fov")?,
            detailed: c.flag("detailed")?,
            auto_delete: c.flag("auto_delete")?,
        })
    }

    pub fn render_points(effect: &EffectNode) -> Result<bool, TrackingError> {
        Controls(effect).flag("render_points")
    }
    pub fn show_warning(effect: &EffectNode) -> Result<bool, TrackingError> {
        Ok(!Controls(effect).flag("hide_warning")?)
    }
    pub fn projected(effect: &EffectNode) -> Result<bool, TrackingError> {
        match Controls(effect).key("show_points")? {
            "measured" => Ok(false),
            "projected" => Ok(true),
            _ => Err(invalid("unknown camera display mode")),
        }
    }
    pub fn validate(&self, n: usize) -> Result<(), TrackingError> {
        if !(2..=MAX_TRACK_FRAMES).contains(&n) {
            return Err(invalid("camera tracking needs at least two samples"));
        }
        if !(0.01..=179.99).contains(&self.horizontal_fov) {
            return Err(invalid(
                "set a valid full-source horizontal field of view before camera tracking",
            ));
        }
        Ok(())
    }

    pub(super) fn lens(
        &self,
        picture: ResolvedPictureGeometry,
        raster: [u32; 2],
    ) -> Result<CameraIntrinsics, TrackingError> {
        let res = picture.encoded_resolution();
        CameraIntrinsics::from_source_crop(
            [res.width, res.height],
            [0., 0., res.width.into(), res.height.into()],
            raster,
            self.horizontal_fov.into(),
            picture.sample_aspect_ratio().to_f64(),
        )
        .map_err(invalid)
    }

    pub(super) fn matching(&self) -> PointTrackingSettings {
        let radius = match self.shot_type {
            ShotType::Standard => 18,
            ShotType::Slow => 10,
            ShotType::Fast => 38,
            ShotType::Handheld => 26,
        };
        PointTrackingSettings {
            search_radius: radius + if self.detailed { 6 } else { 0 },
            ..Default::default()
        }
    }
    pub(super) fn features(&self) -> usize {
        if self.detailed {
            super::MAX_FEATURES
        } else if self.shot_type == ShotType::Handheld {
            48
        } else {
            36
        }
    }
}
