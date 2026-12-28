//! Persistent, ordered distortions. Tool changes never reinterpret an earlier stroke.

use serde::{Deserialize, Serialize};
use serde_json::Value;

const KEY: &str = "liquify_strokes_v1";
const MAX_STROKES: usize = 256;
const MAX_POINTS: usize = 32_768;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiquifyTool {
    #[default]
    Warp,
    Turbulence,
    TwirlClockwise,
    TwirlCounterclockwise,
    Pucker,
    Bloat,
    Shift,
    Reflection,
    Clone,
    Reconstruct,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reconstruction {
    #[default]
    Revert,
    Displace,
    Similarity,
    Affine,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiquifyBrush {
    pub tool: LiquifyTool,
    pub diameter: f32,
    pub pressure: f32,
    pub jitter: f32,
    pub reconstruction: Reconstruction,
    /// Clip-normalized source of an existing distortion. Only used for cloning.
    pub clone_source: [f32; 2],
    /// Keep the source at a fixed offset from the moving brush.
    pub clone_offset: bool,
}

impl Default for LiquifyBrush {
    fn default() -> Self {
        Self {
            tool: LiquifyTool::Warp,
            diameter: 64.,
            pressure: 50.,
            jitter: 70.,
            reconstruction: Reconstruction::Revert,
            clone_source: [0.5; 2],
            clone_offset: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiquifyStroke {
    pub brush: LiquifyBrush,
    pub normalized_path: Vec<[f32; 2]>,
}

/// The mesh is static in Clip space. Strength, placement and mask can animate.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<LiquifyStroke>")]
pub struct LiquifyStrokes(Vec<LiquifyStroke>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LiquifyError {
    #[error("invalid liquify tool settings or path")]
    InvalidStroke,
    #[error("liquify stroke or raster budget exceeded")]
    Budget,
    #[error("invalid liquify raster or mesh placement")]
    InvalidGrid,
    #[error("liquify freeze mask: {0}")]
    Mask(#[from] crate::MaskRasterError),
}

impl TryFrom<Vec<LiquifyStroke>> for LiquifyStrokes {
    type Error = LiquifyError;
    fn try_from(value: Vec<LiquifyStroke>) -> Result<Self, Self::Error> {
        let mut strokes = Self::default();
        for stroke in value {
            strokes.append(stroke)?;
        }
        Ok(strokes)
    }
}

impl LiquifyStrokes {
    /// Decode the ordered liquify strokes from the effect parameter object.
    pub fn from_params(params: &Value) -> Result<Self, serde_json::Error> {
        params
            .get(KEY)
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map(Option::unwrap_or_default)
    }

    /// Store the deformation strokes while retaining unrelated parameters.
    pub fn store_in_params(&self, params: &mut Value) -> Result<(), serde_json::Error> {
        let state = serde_json::to_value(self)?;
        if params.is_null() {
            *params = serde_json::json!({});
        }
        let object = params.as_object_mut().ok_or_else(|| {
            <serde_json::Error as serde::ser::Error>::custom("expected effect parameters object")
        })?;
        object.insert(KEY.to_owned(), state);
        Ok(())
    }

    /// Validate and append a gesture to the deformation history.
    pub fn append(&mut self, stroke: LiquifyStroke) -> Result<(), LiquifyError> {
        let path = &stroke.normalized_path;
        if self.0.len() >= MAX_STROKES
            || path.len().saturating_add(self.0.iter().map(|s| s.normalized_path.len()).sum())
                > MAX_POINTS
        {
            return Err(LiquifyError::Budget);
        }
        let b = stroke.brush;
        if !(1.0..=600.0).contains(&b.diameter)
            || !(1.0..=100.0).contains(&b.pressure)
            || !(1.0..=100.0).contains(&b.jitter)
            || path.is_empty()
            || path
                .iter()
                .flatten()
                .chain(&b.clone_source)
                .any(|v| !(-16.0..=16.0).contains(v))
        {
            return Err(LiquifyError::InvalidStroke);
        }
        self.0.push(stroke);
        Ok(())
    }

    /// Borrow the deformation strokes in application order.
    pub fn as_slice(&self) -> &[LiquifyStroke] {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordered_tool_snapshots_round_trip_without_replacing_other_params() {
        let mut strokes = LiquifyStrokes::default();
        for tool in [LiquifyTool::Bloat, LiquifyTool::Reconstruct] {
            strokes
                .append(LiquifyStroke {
                    brush: LiquifyBrush { tool, diameter: 600., ..Default::default() },
                    normalized_path: vec![[0.25, 0.2], [0.5, 0.6]],
                })
                .unwrap();
        }
        let mut p = serde_json::json!({"other":7});
        strokes.store_in_params(&mut p).unwrap();
        assert_eq!(p["other"], 7);
        assert_eq!(LiquifyStrokes::from_params(&p).unwrap(), strokes);
        p[KEY][1]["brush"]["diameter"] = serde_json::json!(601);
        assert!(LiquifyStrokes::from_params(&p).is_err());
    }

    #[test]
    fn invalid_stroke_does_not_mutate_the_mesh() {
        let mut strokes = LiquifyStrokes::default();
        for path in [vec![], vec![[f32::NAN, 0.]], vec![[0.; 2]; MAX_POINTS + 1]] {
            assert!(strokes
                .append(LiquifyStroke {
                    brush: LiquifyBrush::default(),
                    normalized_path: path
                })
                .is_err());
        }
        assert!(strokes.as_slice().is_empty());
    }
}
