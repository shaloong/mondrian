//! Discrete panel input. Only the host maps a tick to an authoring value.
use super::broker::{Field, Setting};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Range {
    pub field: Field,
    pub min: f32,
    pub max: f32,
    pub steps: u16,
    pub initial: u16,
}

impl Range {
    pub fn valid(self) -> bool {
        self.initial <= self.steps
            && self.min < self.max
            && self.setting(0).is_some()
            && self.setting(self.steps).is_some()
    }

    pub fn value(self, tick: u16) -> Option<f32> {
        if self.steps == 0 || tick > self.steps {
            return None;
        }
        // Weighted endpoints avoid overflow for opposite extremes and
        // cancellation at the last tick, even on asymmetric domains.
        let v = ((f64::from(self.min) * f64::from(self.steps - tick)
            + f64::from(self.max) * f64::from(tick))
            / f64::from(self.steps)) as f32;
        Some(v)
    }

    pub fn setting(self, tick: u16) -> Option<Setting> {
        let v = self.value(tick)?;
        let setting = match self.field {
            Field::Opacity => Setting::Opacity(v),
            Field::RotationDegrees => Setting::RotationDegrees(v),
            Field::Scale => Setting::Scale([v, v]),
            Field::Anchor | Field::Position => return None,
        };
        setting.valid().then_some(setting)
    }
}
