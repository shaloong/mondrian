//! Explicit depth image profile of the scene-linear aperture integrator.

use super::*;
use std::sync::Arc;

/// Maximum physical radii, normalized focal band and map sampling policy.
/// The authored Y radius remains independent when the axes are locked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthBlurParameters {
    pub radius_x: f32,
    pub radius_y: f32,
    pub lock_xy: bool,
    pub z_scale: f32,
    pub focal_point: f32,
    pub depth_of_field: f32,
    pub map_channel: LensMapChannel,
    pub map_filter: AuxiliaryFilter,
    pub luminance: [f32; 3],
}

impl Default for DepthBlurParameters {
    fn default() -> Self {
        Self {
            radius_x: 1.,
            radius_y: 1.,
            lock_xy: true,
            z_scale: 200.,
            focal_point: 0.,
            depth_of_field: 0.,
            map_channel: LensMapChannel::Luminance,
            map_filter: AuxiliaryFilter::Linear,
            luminance: mondrian_core::WorkingColorSpace::LinearRec709.luminance_coefficients(),
        }
    }
}

/// Nonnegative normalized radii relative to the larger physical axis.
/// Zero on a single axis is a one-dimensional footprint, not a singular lens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct DepthResponse {
    pub axes: [f32; 2],
    pub slope: f32,
    pub half_width: f32,
    pub filter: AuxiliaryFilter,
}
impl DepthResponse {
    pub fn radius(self, depth: f32, focus: f32, maximum: f32) -> f32 {
        let outside = (depth.clamp(0., 1.) - focus).abs() - self.half_width;
        if outside <= FOCUS_EPSILON {
            0.
        } else {
            maximum * (outside * self.slope).min(1.)
        }
    }

    pub fn sampling(self, physical_step: [f32; 2]) -> ApertureSampling {
        let [sx, sy] = std::array::from_fn(|i| self.axes[i] / physical_step[i]);
        ApertureSampling {
            pixels_per_unit: [sx, sy],
            major_step: if sx >= sy { [1., 0.] } else { [0., 1.] },
            major_length: sx.max(sy),
            minor_length: sx.min(sy),
        }
    }
}

/// Validation failures for a depth profile, independent of the lens UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DepthBlurError {
    #[error("Depth blur radius, focus, depth range, scale or luminance is invalid")]
    Range,
    #[error("Depth blur aperture is invalid: {0:?}")]
    Aperture(ApertureError),
}

impl From<CameraLensBlurError> for DepthBlurError {
    fn from(error: CameraLensBlurError) -> Self {
        match error {
            CameraLensBlurError::Range => Self::Range,
            CameraLensBlurError::Aperture(error) => Self::Aperture(error),
        }
    }
}

/// A depth-map operation can only be built with this validated aperture profile.
#[derive(Debug, Clone, PartialEq)]
pub struct DepthBlurGrade(pub(crate) Arc<CameraLensBlurGrade>);

impl DepthBlurGrade {
    /// Validate every stored component, including Y while the lock is active.
    pub fn new(p: DepthBlurParameters) -> Result<Self, DepthBlurError> {
        if ![p.radius_x, p.radius_y].into_iter().all(|r| (0.0..=500.).contains(&r))
            || !(0.0..=1000.).contains(&p.z_scale)
            || !(0.0..=1.).contains(&p.depth_of_field)
        {
            return Err(DepthBlurError::Range);
        }
        let axes = [p.radius_x, if p.lock_xy { p.radius_x } else { p.radius_y }];
        let radius = axes[0].max(axes[1]);
        let response = DepthResponse {
            axes: if radius == 0. {
                [0.; 2]
            } else {
                axes.map(|v| v / radius)
            },
            slope: p.z_scale * 0.01,
            half_width: 0.5 * p.depth_of_field,
            filter: p.map_filter,
        };
        let in_focus = p.focal_point.max(1. - p.focal_point) - response.half_width <= FOCUS_EPSILON;
        let mut kernel = CameraLensBlurGrade::new(CameraLensBlurParameters {
            radius: if response.slope == 0. || in_focus {
                0.
            } else {
                radius
            },
            focus: p.focal_point,
            luminance: p.luminance,
            map_channel: p.map_channel,
            map_placement: LensMapPlacement::StretchToFit,
            blades: 8,
            roundness: 1.,
            fringe: 0.,
            linear: true,
            ..Default::default()
        })?;
        kernel.depth = Some(response);
        Ok(Self(Arc::new(kernel)))
    }

    /// A zero response needs no depth input.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.0.is_identity()
    }

    /// Same policy for frame execution and external graph admission.
    #[must_use]
    pub fn auxiliary_sampling(&self) -> AuxiliarySampling {
        self.0.auxiliary_sampling()
    }
}

/// Evaluate an explicit map on its own extent and sampling grid.
pub fn depth_blur_frame_f32(
    primary: EffectFloatFrameView<'_>,
    map: AuxiliaryFloatFrame<'_>,
    grade: &DepthBlurGrade,
) -> Result<crate::EffectFloatFrame, EffectFloatFrameError> {
    camera_lens_blur_frame_f32(primary, Some(map), *grade.0)
}
