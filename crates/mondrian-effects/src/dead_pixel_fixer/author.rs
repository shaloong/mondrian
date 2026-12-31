use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::DeadPixelFixerError;

const STATE_KEY: &str = "dead_pixel_patches_v1";
const MAX_PATCHES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchShape {
    Ellipse,
    Rectangle,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PatchFill {
    Grid,
    Clone { center: [f32; 2] },
}

/// Position of the selected clip mask at one exact clip-local author time.
/// Only translation is transferred. Shape size, feather and opacity must not
/// change a sensor repair's physical footprint or its donor spacing.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "[f32; 2]")]
pub struct RepairAnchor([f32; 2]);

impl TryFrom<[f32; 2]> for RepairAnchor {
    type Error = DeadPixelFixerError;

    fn try_from(point: [f32; 2]) -> Result<Self, Self::Error> {
        point
            .into_iter()
            .all(|x| (-16.0..=16.0).contains(&x))
            .then_some(Self(point))
            .ok_or(DeadPixelFixerError::InvalidAnchor)
    }
}

impl RepairAnchor {
    /// Use the geometric center for primitives or the mean of the path's
    /// authored vertices. Editing a Bezier handle alone cannot move the patch.
    pub fn from_mask(mask: &crate::MaskEvaluation) -> Result<Self, DeadPixelFixerError> {
        use crate::MaskShape;
        let center = match &mask.shape {
            MaskShape::Rectangle { x, y, width, height, .. } => [x + width * 0.5, y + height * 0.5],
            MaskShape::Ellipse { center, .. } => center.to_array(),
            MaskShape::Path { points, .. } => {
                if points.is_empty() {
                    return Err(DeadPixelFixerError::InvalidAnchor);
                }
                std::array::from_fn(|axis| {
                    (points.iter().map(|p| f64::from(p.position[axis])).sum::<f64>()
                        / points.len() as f64) as f32
                })
            }
        };
        center.try_into()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairPatch {
    pub id: u32,
    /// Center in normalized Clip source coordinates.
    pub center: [f32; 2],
    /// Mask anchor captured on Add or Apply Settings. None is sensor-fixed.
    pub follow_anchor: Option<RepairAnchor>,
    /// Width and height in physical source pixels.
    pub size: [f32; 2],
    /// Feather as a fraction of the patch radius.
    pub feather: f32,
    pub shape: PatchShape,
    pub fill: PatchFill,
    pub enabled: bool,
}

impl RepairPatch {
    /// Aligned cloning reuses this displacement in normalized source space.
    pub fn clone_offset(self) -> Option<[f32; 2]> {
        match self.fill {
            PatchFill::Clone { center } => {
                Some(std::array::from_fn(|i| center[i] - self.center[i]))
            }
            PatchFill::Grid => None,
        }
    }

    /// Evaluate both ends of a clone in source coordinates without clamping.
    /// A patch partly outside the image still contributes inside the frame.
    pub fn projected(mut self, current: Option<RepairAnchor>) -> Self {
        if let (Some(origin), Some(current)) = (self.follow_anchor, current) {
            let shift = |p: [f32; 2]| std::array::from_fn(|i| p[i] + (current.0[i] - origin.0[i]));
            self.center = shift(self.center);
            if let PatchFill::Clone { center } = &mut self.fill {
                *center = shift(*center);
            }
            self.follow_anchor = Some(current);
        }
        self
    }

    fn validate(self) -> Result<(), DeadPixelFixerError> {
        let valid_center =
            |center: [f32; 2]| center.into_iter().all(|value| (0.0..=1.0).contains(&value));
        if self.id == 0
            || !valid_center(self.center)
            || !self.size.into_iter().all(|value| (1.0..=500.0).contains(&value))
            || !(0.0..=1.0).contains(&self.feather)
            || matches!(self.fill, PatchFill::Clone { center } if !valid_center(center))
        {
            return Err(DeadPixelFixerError::InvalidPatch);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<RepairPatch>")]
pub struct RepairPatches(Vec<RepairPatch>);

impl TryFrom<Vec<RepairPatch>> for RepairPatches {
    type Error = DeadPixelFixerError;

    fn try_from(patches: Vec<RepairPatch>) -> Result<Self, Self::Error> {
        if patches.len() > MAX_PATCHES {
            return Err(DeadPixelFixerError::PatchBudget);
        }
        let mut ids = HashSet::with_capacity(patches.len());
        for patch in &patches {
            patch.validate()?;
            if !ids.insert(patch.id) {
                return Err(DeadPixelFixerError::InvalidPatch);
            }
        }
        Ok(Self(patches))
    }
}

impl RepairPatches {
    /// Decode the authored repair patches from the effect parameter object.
    pub fn from_params(params: &Value) -> Result<Self, serde_json::Error> {
        params
            .get(STATE_KEY)
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map(Option::unwrap_or_default)
    }

    /// Write the repair patches while retaining unrelated effect parameters.
    pub fn store_in_params(&self, params: &mut Value) -> Result<(), serde_json::Error> {
        let state = serde_json::to_value(self)?;
        if let Some(object) = params.as_object_mut() {
            object.insert(STATE_KEY.into(), state);
        } else {
            *params = serde_json::json!({ (STATE_KEY): state });
        }
        Ok(())
    }

    /// Borrow patches in authoring order.
    pub fn as_slice(&self) -> &[RepairPatch] {
        &self.0
    }

    /// Allocate the next patch identifier, reporting exhausted identifier space.
    pub fn next_identity(&self) -> Result<u32, DeadPixelFixerError> {
        self.0
            .iter()
            .map(|patch| patch.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(DeadPixelFixerError::InvalidPatch)
    }
}
