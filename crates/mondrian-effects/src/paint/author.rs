//! Validated, ordered paint strokes in a Clip's stable author-time domain.

use mondrian_core::TimelineTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

const STATE_KEY: &str = "paint_strokes_v1";
const MAX_STROKES: usize = 256;
const MAX_POINTS: usize = 32_768;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaintToolKind {
    Brush,
    Clone,
    Eraser,
    Smudge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaintBlendMode {
    Normal,
    Add,
    Multiply,
    Screen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "end")]
pub enum StrokeDuration {
    SingleFrame(TimelineTime),
    UntilClipEnd,
    Custom(TimelineTime),
}

impl StrokeDuration {
    /// Resolve a single-frame duration against the supplied time base.
    pub fn single_frame(
        begin: TimelineTime,
        frame_duration: TimelineTime,
    ) -> Result<Self, PaintAuthoringError> {
        let end = begin
            .checked_add(frame_duration)
            .map_err(|_| PaintAuthoringError::InvalidTime)?;
        if end <= begin {
            return Err(PaintAuthoringError::InvalidTime);
        }
        Ok(Self::SingleFrame(end))
    }

    fn end(self) -> Option<TimelineTime> {
        match self {
            Self::SingleFrame(end) | Self::Custom(end) => Some(end),
            Self::UntilClipEnd => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaintOptions {
    pub tool: PaintToolKind,
    pub diameter: f32,
    pub hardness: f32,
    pub opacity: f32,
    pub flow: f32,
    pub color: [f32; 4],
    pub spacing: f32,
    pub smoothing: f32,
    pub clone_offset: [f32; 2],
    pub blend: PaintBlendMode,
}

impl Default for PaintOptions {
    fn default() -> Self {
        Self {
            tool: PaintToolKind::Brush,
            diameter: 20.0,
            hardness: 70.0,
            opacity: 100.0,
            flow: 100.0,
            color: [1.0; 4],
            spacing: 25.0,
            smoothing: 20.0,
            clone_offset: [0.0; 2],
            blend: PaintBlendMode::Normal,
        }
    }
}

impl PaintOptions {
    fn valid(self) -> bool {
        (1.0..=500.0).contains(&self.diameter)
            && (1.0..=200.0).contains(&self.spacing)
            && [self.hardness, self.opacity, self.flow, self.smoothing]
                .into_iter()
                .all(|value| (0.0..=100.0).contains(&value))
            && self.color.into_iter().all(f32::is_finite)
            && (0.0..=1.0).contains(&self.color[3])
            && self.clone_offset.into_iter().all(f32::is_finite)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaintStroke {
    pub id: u32,
    pub begin: TimelineTime,
    pub duration: StrokeDuration,
    pub options: PaintOptions,
    pub normalized_path: Vec<[f32; 2]>,
}

impl PaintStroke {
    fn validate(&self) -> Result<(), PaintAuthoringError> {
        if self.id == 0 {
            return Err(PaintAuthoringError::InvalidIdentity);
        }
        if self.duration.end().is_some_and(|end| end <= self.begin) {
            return Err(PaintAuthoringError::InvalidTime);
        }
        if !self.options.valid() {
            return Err(PaintAuthoringError::InvalidOptions);
        }
        if self.normalized_path.is_empty()
            || self.normalized_path.iter().flatten().any(|v| !(-16.0..=16.0).contains(v))
        {
            return Err(PaintAuthoringError::InvalidGeometry);
        }
        Ok(())
    }

    /// Whether this stroke contributes at the exact authoring time.
    pub fn visible_at(&self, time: TimelineTime) -> bool {
        self.begin <= time && self.duration.end().is_none_or(|end| time < end)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<PaintStroke>")]
pub struct PaintStrokes(Vec<PaintStroke>);

impl TryFrom<Vec<PaintStroke>> for PaintStrokes {
    type Error = PaintAuthoringError;

    fn try_from(value: Vec<PaintStroke>) -> Result<Self, Self::Error> {
        if value.len() > MAX_STROKES {
            return Err(PaintAuthoringError::BudgetExceeded);
        }
        let mut count = 0usize;
        let mut ids = HashSet::with_capacity(value.len());
        for stroke in &value {
            stroke.validate()?;
            if !ids.insert(stroke.id) {
                return Err(PaintAuthoringError::InvalidIdentity);
            }
            count = count
                .checked_add(stroke.normalized_path.len())
                .filter(|count| *count <= MAX_POINTS)
                .ok_or(PaintAuthoringError::BudgetExceeded)?;
        }
        Ok(Self(value))
    }
}

impl PaintStrokes {
    /// Read persisted paint strokes in their original stacking order.
    pub fn from_params(params: &Value) -> Result<Self, serde_json::Error> {
        params
            .get(STATE_KEY)
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map(Option::unwrap_or_default)
    }

    /// Update the paint stroke payload while preserving unrelated parameters.
    pub fn store_in_params(&self, params: &mut Value) -> Result<(), serde_json::Error> {
        let state = serde_json::to_value(self)?;
        if let Some(object) = params.as_object_mut() {
            object.insert(STATE_KEY.to_owned(), state);
        } else {
            *params = serde_json::json!({ (STATE_KEY): state });
        }
        Ok(())
    }

    /// Validate and append a stroke to the ordered paint layer.
    pub fn append(&mut self, stroke: PaintStroke) -> Result<(), PaintAuthoringError> {
        if self.0.len() >= MAX_STROKES
            || self.0.iter().map(|item| item.normalized_path.len()).sum::<usize>()
                > MAX_POINTS.saturating_sub(stroke.normalized_path.len())
            || stroke.normalized_path.len() > MAX_POINTS
        {
            return Err(PaintAuthoringError::BudgetExceeded);
        }
        stroke.validate()?;
        if self.0.iter().any(|item| item.id == stroke.id) {
            return Err(PaintAuthoringError::InvalidIdentity);
        }
        self.0.push(stroke);
        Ok(())
    }

    /// Return the next stroke identifier or report exhaustion.
    pub fn next_identity(&self) -> Result<u32, PaintAuthoringError> {
        self.0
            .iter()
            .map(|stroke| stroke.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(PaintAuthoringError::InvalidIdentity)
    }

    /// Iterate only visible strokes while preserving their stacking order.
    pub fn visible_at(&self, time: TimelineTime) -> impl Iterator<Item = &PaintStroke> {
        self.0.iter().filter(move |stroke| stroke.visible_at(time))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PaintAuthoringError {
    InvalidIdentity,
    InvalidTime,
    InvalidOptions,
    InvalidGeometry,
    BudgetExceeded,
}

impl std::fmt::Display for PaintAuthoringError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InvalidIdentity => "invalid paint stroke identity",
            Self::InvalidTime => "invalid paint stroke time",
            Self::InvalidOptions => "invalid paint stroke options",
            Self::InvalidGeometry => "invalid paint stroke path",
            Self::BudgetExceeded => "paint stroke authoring budget exceeded",
        };
        f.write_str(message)
    }
}

impl std::error::Error for PaintAuthoringError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke() -> PaintStroke {
        PaintStroke {
            id: 1,
            begin: TimelineTime::ZERO,
            duration: StrokeDuration::UntilClipEnd,
            options: PaintOptions::default(),
            normalized_path: vec![[0.5, 0.5]],
        }
    }

    #[test]
    fn saved_state_keeps_stroke_order_and_other_authoring_data() {
        let mut first = stroke();
        first.id = 3;
        let strokes = PaintStrokes::try_from(vec![first, stroke()]).unwrap();
        let mut params = serde_json::json!({ "preserved": 1 });
        strokes.store_in_params(&mut params).unwrap();
        assert_eq!(params["preserved"], 1);
        assert_eq!(PaintStrokes::from_params(&params).unwrap(), strokes);
        assert_eq!(strokes.next_identity().unwrap(), 4);
    }

    #[test]
    fn single_frame_and_custom_bounds_are_half_open_in_stable_clip_time() {
        let before = TimelineTime::new(-1, 24).unwrap();
        let frame = TimelineTime::new(1, 24).unwrap();
        let end = TimelineTime::new(2, 24).unwrap();
        let mut single = stroke();
        single.duration = StrokeDuration::single_frame(single.begin, frame).unwrap();
        let mut second = PaintStroke {
            id: 2,
            begin: frame,
            duration: StrokeDuration::Custom(end),
            ..stroke()
        };
        let finite = PaintStrokes::try_from(vec![single.clone(), second.clone()]).unwrap();
        let visible = |t| finite.visible_at(t).map(|s| s.id).collect::<Vec<_>>();
        assert!(visible(before).is_empty());
        assert_eq!(visible(TimelineTime::ZERO), [1]);
        assert_eq!(visible(frame), [2]);
        assert!(visible(end).is_empty());
        second.duration = StrokeDuration::UntilClipEnd;
        assert!(second.visible_at(end));
        assert_eq!(
            StrokeDuration::single_frame(single.begin, before),
            Err(PaintAuthoringError::InvalidTime)
        );
    }

    #[test]
    fn absent_state_is_empty_and_invalid_updates_never_replace_a_prior_list() {
        let params = serde_json::json!({"other": true});
        assert!(PaintStrokes::from_params(&params).unwrap().0.is_empty());
        let mut strokes = PaintStrokes::default();
        strokes.append(stroke()).unwrap();
        let before = strokes.clone();
        assert_eq!(
            strokes.append(stroke()),
            Err(PaintAuthoringError::InvalidIdentity)
        );
        let invalid = PaintStroke {
            id: 2,
            normalized_path: vec![[0.0, f32::INFINITY]],
            ..stroke()
        };
        assert_eq!(
            strokes.append(invalid),
            Err(PaintAuthoringError::InvalidGeometry)
        );
        assert_eq!(strokes, before);
        let mut params = params;
        params[STATE_KEY] = serde_json::json!([stroke(), stroke()]);
        assert!(PaintStrokes::from_params(&params).is_err());
    }
}
