//! Independent, target-local keyframes. No capture evidence or dependency
//! on the source clip survives a cross-layer transfer.
mod continuity;
#[cfg(test)]
mod tests;

use super::{
    bounds,
    motion::{MotionAnalysis, MotionPayload},
    TrackingError,
};
use crate::{EffectNode, EffectType, MotionWarpGrade};
use mondrian_core::TimelineTime;
use serde_json::Value;

type Grid = [[f32; 2]; 9];
type Sample = (TimelineTime, Grid);
const REVISION: u32 = 1;

fn invalid(reason: &str) -> TrackingError {
    TrackingError::InvalidSettings(reason.to_owned())
}

fn target(effect: &EffectNode) -> Result<(), TrackingError> {
    if effect.effect_type != EffectType::PlanarTracker {
        return Err(invalid("baked mesh requires a planar tracker"));
    }
    if !effect.params.is_null() && !effect.params.is_object() {
        return Err(invalid("invalid planar tracker metadata"));
    }
    Ok(())
}

fn exclusive(effect: &EffectNode) -> Result<(), TrackingError> {
    if effect.params.get(MotionAnalysis::KEY).is_some() {
        return Err(invalid("a planar mesh cannot also carry clip analysis"));
    }
    Ok(())
}

fn grade(grid: Grid) -> Result<MotionWarpGrade, TrackingError> {
    MotionWarpGrade::surface(grid.map(|p| p.map(f64::from)))
        .map_err(|_| TrackingError::DegenerateTransform)
}

/// An immutable, validated target-layer animation, in frame-edge UV.
#[derive(Debug, Clone, PartialEq)]
pub struct BakedMesh {
    samples: Box<[Sample]>,
}

impl BakedMesh {
    /// Reserved project metadata for the target layer.
    pub const KEY: &'static str = "baked_planar_mesh";
    /// Maximum samples emitted by a transfer, including its final key.
    pub const MAX_SAMPLES: usize = bounds::MAX_TRACK_FRAMES + 1;

    /// Accept an ordered series only if both keys and all interpolation
    /// intervals are invertible. An entirely mirrored surface is allowed.
    pub fn new(samples: Vec<(TimelineTime, [[f32; 2]; 9])>) -> Result<Self, TrackingError> {
        Self::check_count(samples.len())?;
        for (i, (time, grid)) in samples.iter().enumerate() {
            grade(*grid)?;
            if i > 0 {
                let (previous, start) = &samples[i - 1];
                if previous >= time {
                    return Err(invalid("baked mesh times must increase strictly"));
                }
                if !continuity::invertible(start, grid) {
                    return Err(TrackingError::DegenerateTransform);
                }
            }
        }
        Ok(Self { samples: samples.into_boxed_slice() })
    }

    fn check_count(n: usize) -> Result<(), TrackingError> {
        if (1..=Self::MAX_SAMPLES).contains(&n) {
            Ok(())
        } else {
            Err(invalid("invalid baked mesh sample count"))
        }
    }

    /// Presence only. Malformed data must still reach the validating reader.
    pub fn is_baked(effect: &EffectNode) -> bool {
        effect.effect_type == EffectType::PlanarTracker && effect.params.get(Self::KEY).is_some()
    }

    /// Replace a single metadata entry after validation and encoding succeed.
    pub fn store_in_effect(&self, effect: &mut EffectNode) -> Result<(), TrackingError> {
        target(effect)?;
        exclusive(effect)?;
        let rows = self
            .samples
            .iter()
            .map(|(time, grid)| {
                serde_json::to_value(([time.numerator(), time.denominator()], grid))
                    .map_err(|_| invalid("cannot encode planar mesh sample"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut record = serde_json::Map::new();
        record.insert("revision".into(), Value::from(REVISION));
        record.insert("samples".into(), Value::Array(rows));
        effect.params[Self::KEY] = Value::Object(record);
        Ok(())
    }

    /// Read directly from the project value. Check capacity before allocating
    /// the fixed-size rows, without cloning a potentially large metadata tree.
    pub fn from_effect(effect: &EffectNode) -> Result<Option<Self>, TrackingError> {
        target(effect)?;
        let Some(record) = effect.params.get(Self::KEY) else {
            return Ok(None);
        };
        exclusive(effect)?;
        if record.as_object().is_none_or(|object| object.len() != 2)
            || record.get("revision").and_then(Value::as_u64) != Some(u64::from(REVISION))
        {
            return Err(invalid("unknown baked mesh format"));
        }
        let rows = record.get("samples").ok_or_else(|| invalid("missing baked mesh samples"))?;
        let samples = bounds::mapped(
            rows,
            1..=Self::MAX_SAMPLES,
            |([n, d], grid): ([i64; 2], Grid)| {
                let time = TimelineTime::new(n, d).map_err(|_| "invalid baked mesh time")?;
                if time.numerator() != n || time.denominator() != d {
                    return Err("noncanonical baked mesh time");
                }
                Ok((time, grid))
            },
        )
        .map_err(|e| invalid(&format!("invalid baked mesh sample: {e}")))?;
        Self::new(samples).map(Some)
    }

    /// Hold both ends. Only project an interval to floating point after
    /// subtracting times, preserving adjacent ticks at large offsets.
    pub fn grade_at(&self, time: TimelineTime) -> Result<MotionWarpGrade, TrackingError> {
        let i = self.samples.partition_point(|(t, _)| *t < time);
        if i == self.samples.len() {
            return grade(self.samples[i - 1].1);
        }
        let (end, b) = self.samples[i];
        if i == 0 || end == time {
            return grade(b);
        }
        let (start, a) = self.samples[i - 1];
        let t = fraction(start, time, end);
        let points = std::array::from_fn(|j| {
            std::array::from_fn(|c| {
                let left = f64::from(a[j][c]);
                left + t * (f64::from(b[j][c]) - left)
            })
        });
        MotionWarpGrade::surface(points).map_err(|_| TrackingError::DegenerateTransform)
    }

    /// Inline storage plus exactly one owned slice.
    pub fn retained_bytes_estimate(&self) -> usize {
        size_of::<Self>() + size_of_val(self.samples.as_ref())
    }
}

fn fraction(start: TimelineTime, time: TimelineTime, end: TimelineTime) -> f64 {
    // Cross-products of signed i64 numerators and positive i64 denominators
    // and their differences fit in i128, even for opposite signed extrema.
    let distance = |t: TimelineTime| {
        i128::from(t.numerator()) * i128::from(start.denominator())
            - i128::from(start.numerator()) * i128::from(t.denominator())
    };
    (distance(time) as f64 * end.denominator() as f64)
        / (distance(end) as f64 * time.denominator() as f64)
}
