use super::{invalid, MotionRequest};
use crate::tracking::{
    planar::{PlanarMode, PlanarRequest},
    reframe::{ReframePreference, ReframeRequest},
    trajectories::MAX_TRACK_FRAMES,
    TrackingError,
};
use crate::{EffectNode, EffectType};
use mondrian_core::PropertyValue;

// Read by definition-stable parameter ID so namespaced clip instances and
// fresh nodes follow the same contract. Disabled old curves are not static.
pub(in crate::tracking) struct Controls<'a>(pub(in crate::tracking) &'a EffectNode);

impl<'a> Controls<'a> {
    fn value(&self, name: &str) -> Result<&'a PropertyValue, TrackingError> {
        let effect = self.0;
        let id = effect.effect_type.parameter_id(name).map_err(|e| invalid(&e.to_string()))?;
        let mut matches =
            effect.properties.iter().filter(|(_, p)| p.descriptor.parameter_id() == &id);
        let (_, property) = matches.next().ok_or_else(|| invalid(&format!("missing {name}")))?;
        if matches.next().is_some() || property.is_enabled() || property.is_animated() {
            return Err(invalid(&format!("expected one static {name} control")));
        }
        property.validate().map_err(|e| invalid(&e.to_string()))?;
        Ok(property.static_value())
    }

    pub(in crate::tracking) fn integer<T: TryFrom<i64>>(
        &self,
        name: &str,
    ) -> Result<T, TrackingError> {
        if let PropertyValue::Int(value) = self.value(name)?
            && let Ok(value) = T::try_from(*value)
        {
            return Ok(value);
        }
        Err(invalid(&format!("invalid integer {name}")))
    }

    pub(in crate::tracking) fn float(&self, name: &str) -> Result<f32, TrackingError> {
        match self.value(name)? {
            PropertyValue::Float(value) if value.is_finite() => Ok(*value),
            _ => Err(invalid(&format!("invalid number {name}"))),
        }
    }

    pub(in crate::tracking) fn flag(&self, name: &str) -> Result<bool, TrackingError> {
        match self.value(name)? {
            PropertyValue::Bool(value) => Ok(*value),
            _ => Err(invalid(&format!("invalid switch {name}"))),
        }
    }

    pub(in crate::tracking) fn key(&self, name: &str) -> Result<&'a str, TrackingError> {
        match self.value(name)? {
            PropertyValue::Enum(value) => Ok(value),
            _ => Err(invalid(&format!("invalid selection {name}"))),
        }
    }
}

impl MotionRequest {
    /// Collect only controls that invalidate measurements. Replay-only
    /// settings can change independently without starting another decode.
    pub fn from_effect(effect: &EffectNode) -> Result<Self, TrackingError> {
        if crate::tracking::baked_mesh::BakedMesh::is_baked(effect) {
            return Err(invalid("baked surface motion cannot be reanalyzed"));
        }
        let controls = Controls(effect);
        let request = match effect.effect_type {
            EffectType::PlanarTracker => Self::Planar(PlanarRequest {
                mode: match controls.key("mode")? {
                    "point" => PlanarMode::Point,
                    "plane" => PlanarMode::Plane,
                    "mesh" => PlanarMode::Mesh,
                    _ => return Err(invalid("unknown planar tracking mode")),
                },
                reference: controls.integer("reference_frame")?,
                precision: controls.float("precision")?,
                expansion: controls.float("expansion")?,
                ..PlanarRequest::default()
            }),
            EffectType::RollingShutterRepair => {
                Self::Rolling { detailed: controls.flag("detailed")? }
            }
            EffectType::SphericalStabilizer => Self::Spherical,
            EffectType::CameraTracker => {
                Self::Camera(crate::tracking::camera::CameraRequest::from_effect(effect)?)
            }
            EffectType::AutoReframe => Self::Reframe(ReframeRequest {
                reference: controls.integer("reference_frame")?,
                preference: match controls.key("preference")? {
                    "subject" => ReframePreference::Subject,
                    "action" => ReframePreference::Action,
                    _ => return Err(invalid("unknown reframe preference")),
                },
                sensitivity: controls.float("sensitivity")?,
            }),
            _ => return Err(invalid("expected a clip motion effect")),
        };
        request.validate(MAX_TRACK_FRAMES)?;
        Ok(request)
    }
}
