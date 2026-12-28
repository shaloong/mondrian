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

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairPatch {
    pub id: u32,
    /// Center in normalized Clip source coordinates.
    pub center: [f32; 2],
    /// Width and height in physical source pixels.
    pub size: [f32; 2],
    /// Feather as a fraction of the patch radius.
    pub feather: f32,
    pub shape: PatchShape,
    pub fill: PatchFill,
    pub enabled: bool,
}

impl RepairPatch {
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
