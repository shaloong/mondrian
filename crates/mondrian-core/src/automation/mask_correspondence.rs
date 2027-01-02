//! Persisted pairings between positions on two closed mask contours.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Maximum authored pairs admitted by the bounded deformation solve.
pub const MAX_MASK_CORRESPONDENCE_POINTS: usize = 32;

/// Spacing from a pair to the next pair on the closed contour.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaskCorrespondenceInterpolation {
    /// Use a linear mapping of distance within the interval.
    #[default]
    Linear,
    /// Use monotone cubic distance interpolation at the interval boundaries.
    Smooth,
}

/// One correspondence between source and destination mask arc lengths.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaskCorrespondencePoint {
    /// Stable local identity, independent of the point's editable position.
    pub id: u32,
    /// Fraction of the source contour length in authored winding, in `[0, 1)`.
    pub source: f32,
    /// Fraction of the destination contour length in the source winding, in `[0, 1)`.
    /// Both contours start at their first authored vertex.
    pub destination: f32,
    /// Interpolation from this pair toward its next source neighbour.
    pub interpolation: MaskCorrespondenceInterpolation,
}

/// Validated author correspondence list. Empty means uniform arc-length matching.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<MaskCorrespondencePoint>")]
pub struct MaskCorrespondencePoints(Vec<MaskCorrespondencePoint>);

impl MaskCorrespondencePoints {
    /// Validate the stored identities and both cyclic coordinate sequences.
    pub fn new(points: Vec<MaskCorrespondencePoint>) -> Result<Self, MaskCorrespondenceError> {
        if points.len() > MAX_MASK_CORRESPONDENCE_POINTS {
            return Err(MaskCorrespondenceError::PointCount(points.len()));
        }
        let mut identities = HashSet::with_capacity(points.len());
        for point in &points {
            if point.id == 0 || !identities.insert(point.id) {
                return Err(MaskCorrespondenceError::InvalidIdentity(point.id));
            }
            if !(0.0..1.0).contains(&point.source) || !(0.0..1.0).contains(&point.destination) {
                return Err(MaskCorrespondenceError::InvalidPosition(point.id));
            }
        }
        let mut source_order = points.iter().collect::<Vec<_>>();
        source_order.sort_unstable_by(|a, b| a.source.total_cmp(&b.source));
        if source_order.windows(2).any(|pair| pair[0].source == pair[1].source) {
            return Err(MaskCorrespondenceError::DuplicateSource);
        }
        let mut targets = points.iter().map(|point| point.destination).collect::<Vec<_>>();
        targets.sort_unstable_by(f32::total_cmp);
        if targets.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(MaskCorrespondenceError::DuplicateDestination);
        }
        // The two coordinates use a common winding, with one wrap at the seam.
        if source_order.len() > 2 {
            let descents = source_order
                .iter()
                .zip(source_order.iter().cycle().skip(1))
                .filter(|(left, right)| left.destination > right.destination)
                .count();
            if descents != 1 {
                return Err(MaskCorrespondenceError::CrossingPairs);
            }
        }
        Ok(Self(points))
    }

    /// Points in persisted author order.
    pub fn points(&self) -> &[MaskCorrespondencePoint] {
        &self.0
    }

    /// Key the entire set as a unit. A different topology has no unambiguous
    /// in-between, so a cut uses the left set until the next exact key.
    pub(super) fn interpolate(&self, right: &Self, t: f64) -> Self {
        if self.0.is_empty() || self.0.len() != right.0.len() || t <= 0.0 || self == right {
            return self.clone();
        }
        let Some(points) = self.interpolated_points(right, t) else {
            return self.clone();
        };
        // Very close neighbours can coincide when projected back to f32.
        // Do not publish a singular correspondence to the deformation solve.
        Self::new(points).unwrap_or_else(|_| self.clone())
    }

    fn interpolated_points(&self, right: &Self, t: f64) -> Option<Vec<MaskCorrespondencePoint>> {
        // Both masks use the same cyclic order. Start from a stable identity
        // so the author can move points through the first vertex or reorder
        // stored rows without changing the path taken by their neighbours.
        let ordered = |set: &Self| {
            let mut order: Vec<_> = (0..set.0.len()).collect();
            order.sort_unstable_by(|&a, &b| set.0[a].source.total_cmp(&set.0[b].source));
            let anchor = order.iter().position(|&i| set.0[i].id == self.0[0].id)?;
            order.rotate_left(anchor);
            Some(order)
        };
        let left = ordered(self)?;
        let next = ordered(right)?;
        if left.iter().zip(&next).any(|(&a, &b)| self.0[a].id != right.0[b].id) {
            return None;
        }
        let mut result = self.0.clone();
        for source in [true, false] {
            let position = |p: MaskCorrespondencePoint| {
                f64::from(if source { p.source } else { p.destination })
            };
            // Unroll each circle once. Choose a single integer turn for the
            // whole contour minimizing total squared motion. Shortest paths
            // per point could independently cross adjacent landmarks.
            let at = |set: &Self, i: usize, anchor: usize| {
                let p = position(set.0[i]);
                if p < position(set.0[anchor]) {
                    p + 1.0
                } else {
                    p
                }
            };
            let offsets = || {
                left.iter()
                    .zip(&next)
                    .map(|(&a, &b)| (a, at(right, b, next[0]) - at(self, a, left[0])))
            };
            let turn = (offsets().map(|(_, delta)| delta).sum::<f64>() / left.len() as f64).round();
            for (i, delta) in offsets() {
                let p = (position(self.0[i]) + (delta - turn) * t).rem_euclid(1.0) as f32;
                let p = if p == 1.0 { 0.0 } else { p };
                if source {
                    result[i].source = p;
                } else {
                    result[i].destination = p;
                }
            }
        }
        Some(result)
    }

    /// Insert a pair halfway along the widest source interval that can be
    /// split on both contours. Preserve author order and outgoing interpolation.
    /// Returns `None` at the point limit or if no joint interval is representable.
    pub fn with_inserted_midpoint(&self) -> Option<Self> {
        if self.0.len() >= MAX_MASK_CORRESPONDENCE_POINTS {
            return None;
        }
        let id = (1..=MAX_MASK_CORRESPONDENCE_POINTS as u32)
            .find(|id| self.0.iter().all(|p| p.id != *id))?;
        let mut points = self.0.clone();
        let next = if points.is_empty() {
            MaskCorrespondencePoint {
                id,
                source: 0.0,
                destination: 0.0,
                interpolation: MaskCorrespondenceInterpolation::Linear,
            }
        } else {
            let mut order = points.iter().collect::<Vec<_>>();
            order.sort_unstable_by(|a, b| a.source.total_cmp(&b.source));
            order
                .iter()
                .zip(order.iter().cycle().skip(1))
                .filter_map(|(left, right)| {
                    let (source, width) = arc_midpoint(left.source, right.source)?;
                    let (destination, _) = arc_midpoint(left.destination, right.destination)?;
                    Some((
                        width,
                        MaskCorrespondencePoint {
                            id,
                            source,
                            destination,
                            interpolation: left.interpolation,
                        },
                    ))
                })
                .max_by(|a, b| a.0.total_cmp(&b.0))?
                .1
        };
        points.push(next);
        Self::new(points).ok()
    }

    /// Insert at a picked position on either contour. Split the corresponding
    /// interval on the other contour at the same fraction to keep cyclic order.
    pub fn with_inserted_at(&self, source: bool, position: f32) -> Option<Self> {
        if !(0.0..1.0).contains(&position) || self.0.len() == MAX_MASK_CORRESPONDENCE_POINTS {
            return None;
        }
        let id = (1..=MAX_MASK_CORRESPONDENCE_POINTS as u32)
            .find(|id| self.0.iter().all(|p| p.id != *id))?;
        let mut point = MaskCorrespondencePoint {
            id,
            source: position,
            destination: position,
            interpolation: MaskCorrespondenceInterpolation::Linear,
        };
        if !self.0.is_empty() {
            let picked =
                |p: &MaskCorrespondencePoint| if source { p.source } else { p.destination };
            let other = |p: &MaskCorrespondencePoint| if source { p.destination } else { p.source };
            let distance = |p: &MaskCorrespondencePoint| {
                (f64::from(position) - f64::from(picked(p))).rem_euclid(1.0)
            };
            let left = self.0.iter().min_by(|a, b| distance(a).total_cmp(&distance(b)))?;
            let right = self.0.iter().max_by(|a, b| distance(a).total_cmp(&distance(b)))?;
            let width =
                |a: f32, b: f32| f64::from(b) - f64::from(a) + if b <= a { 1.0 } else { 0.0 };
            let fraction = distance(left) / width(picked(left), picked(right));
            let match_at = (f64::from(other(left)) + fraction * width(other(left), other(right)))
                .rem_euclid(1.0) as f32;
            let match_at = if match_at == 1.0 { 0.0 } else { match_at };
            if source {
                point.destination = match_at;
            } else {
                point.source = match_at;
            }
            point.interpolation = left.interpolation;
        }
        let mut points = self.0.clone();
        points.push(point);
        Self::new(points).ok()
    }
}

fn arc_midpoint(start: f32, end: f32) -> Option<(f32, f64)> {
    // Equal endpoints denote the single point's full turn. Work in f64
    // across the seam, then check for collapse on the persisted f32 grid.
    let mut width = f64::from(end) - f64::from(start);
    if end <= start {
        width += 1.0;
    }
    let mid = (f64::from(start) + width * 0.5).fract() as f32;
    let mid = if mid == 1.0 { 0.0 } else { mid };
    (mid != start && mid != end).then_some((mid, width))
}

impl TryFrom<Vec<MaskCorrespondencePoint>> for MaskCorrespondencePoints {
    type Error = MaskCorrespondenceError;

    fn try_from(points: Vec<MaskCorrespondencePoint>) -> Result<Self, Self::Error> {
        Self::new(points)
    }
}

/// An invalid authored correspondence list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MaskCorrespondenceError {
    /// The list exceeds the bounded landmark budget.
    #[error("mask correspondence point count {0} exceeds {MAX_MASK_CORRESPONDENCE_POINTS}")]
    PointCount(usize),
    /// Identities must be nonzero and unique in the list.
    #[error("mask correspondence identity {0} is zero or repeated")]
    InvalidIdentity(u32),
    /// Both arc coordinates must be finite and less than one.
    #[error("mask correspondence {0} must have both positions in [0, 1)")]
    InvalidPosition(u32),
    /// Two pairs occupy the same position on the source mask.
    #[error("mask correspondence source positions must be distinct")]
    DuplicateSource,
    /// Two pairs occupy the same position on the destination mask.
    #[error("mask correspondence destination positions must be distinct")]
    DuplicateDestination,
    /// A mapping that crosses itself cannot define a cyclic pairing.
    #[error("mask correspondence pairs must follow one cycle in the shared winding")]
    CrossingPairs,
}

impl crate::AuthoringFootprint for MaskCorrespondencePoint {
    fn collect_authoring_footprint(
        &self,
        _collector: &mut crate::AuthoringFootprintCollector,
    ) -> Result<(), crate::AuthoringFootprintError> {
        Ok(())
    }
}

impl crate::AuthoringFootprint for MaskCorrespondencePoints {
    fn collect_authoring_footprint(
        &self,
        collector: &mut crate::AuthoringFootprintCollector,
    ) -> Result<(), crate::AuthoringFootprintError> {
        collector.collect(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PropertyDescriptor, PropertyValue};

    fn point(id: u32, source: f32, destination: f32) -> MaskCorrespondencePoint {
        MaskCorrespondencePoint {
            id,
            source,
            destination,
            interpolation: MaskCorrespondenceInterpolation::Smooth,
        }
    }

    #[test]
    fn inserting_pairs_preserves_winding_and_uses_the_bounded_identity_space() {
        let mut pairs = MaskCorrespondencePoints::default();
        for id in 1..=MAX_MASK_CORRESPONDENCE_POINTS {
            let expanded = pairs.with_inserted_midpoint().unwrap();
            assert_eq!(&expanded.points()[..id - 1], pairs.points());
            assert_eq!(expanded.points()[id - 1].id, id as u32);
            pairs = expanded;
        }
        assert!(pairs.with_inserted_midpoint().is_none());
        let single = MaskCorrespondencePoints::new(vec![point(3, 0.75, 0.5)]).unwrap();
        assert_eq!(
            single.with_inserted_midpoint().unwrap().points()[1],
            point(1, 0.25, 0.0)
        );
    }

    #[test]
    fn picked_correspondence_splits_the_same_seam_interval_from_either_side() {
        let pairs =
            MaskCorrespondencePoints::new(vec![point(1, 0.75, 0.5), point(3, 0.25, 0.0)]).unwrap();
        let from_source = pairs.with_inserted_at(true, 0.).unwrap();
        assert_eq!(from_source, pairs.with_inserted_at(false, 0.75).unwrap());
        assert_eq!(from_source.points()[2], point(2, 0.0, 0.75));
        assert!(pairs.with_inserted_at(false, 0.5).is_none());
        assert!(pairs.with_inserted_at(true, f32::NAN).is_none());
    }

    #[test]
    fn insertion_skips_a_source_gap_when_its_target_has_no_interior_float() {
        let pairs = MaskCorrespondencePoints::new(vec![
            point(2, 0.75, 0.5_f32.next_up()),
            point(1, 0.0, 0.5),
        ])
        .unwrap();
        let expanded = pairs.with_inserted_midpoint().unwrap();
        assert_eq!(expanded.points()[2], point(3, 0.875, f32::EPSILON / 4.0));
    }

    #[test]
    fn correspondences_round_trip_as_an_independent_author_value() {
        let points =
            MaskCorrespondencePoints::new(vec![point(7, 0.25, 0.75), point(21, 0.0, 0.5)]).unwrap();
        let value = PropertyValue::MaskCorrespondencePoints(points.clone());
        let json = serde_json::to_string(&value).unwrap();
        assert_eq!(serde_json::from_str::<PropertyValue>(&json).unwrap(), value);
        assert_eq!(points.points()[0].id, 7);
        let descriptor = PropertyDescriptor::new("test.correspondence", "Correspondence", value);
        assert!(descriptor.schema.is_animatable);
        assert_eq!(descriptor.schema.value_type.channel_count(), 1);
    }

    #[test]
    fn timed_correspondences_follow_both_seams_and_preserve_key_identity() {
        use crate::automation::{
            AnimatedProperty, AnimationChannelValue, AutomationQueryTime, InterpolationType,
            Keyframe, PreparedPropertyQuery,
        };
        use crate::{TimeScale, TimelineTime};
        let value = |pairs| {
            PropertyValue::MaskCorrespondencePoints(MaskCorrespondencePoints::new(pairs).unwrap())
        };
        let start = value(vec![point(1, 0.875, 0.125), point(2, 0.25, 0.5)]);
        let end = value(vec![point(2, 0.5, 0.25), point(1, 0.125, 0.875)]);
        let mid = value(vec![point(1, 0.0, 0.0), point(2, 0.375, 0.375)]);
        let mut property = AnimatedProperty::from_descriptor(PropertyDescriptor::new(
            "test.correspondence",
            "Correspondence",
            start.clone(),
        ));
        let a = TimelineTime::ZERO;
        let b = TimelineTime::new(1, 12).unwrap();
        let halfway = TimelineTime::new(1, 24).unwrap();
        property.enable_animation(a).unwrap();
        property.write_value(b, end.clone(), InterpolationType::Linear).unwrap();
        let mut property: AnimatedProperty =
            serde_json::from_slice(&serde_json::to_vec(&property).unwrap()).unwrap();
        property.validate().unwrap();
        assert_eq!(property.evaluate(halfway), mid);
        assert_eq!(property.evaluate(b), end);
        let query =
            PreparedPropertyQuery::prepare(&property, TimeScale::new(24, 1).unwrap()).unwrap();
        for (time, expected) in [
            (-1., &start),
            (0., &start),
            (1., &mid),
            (2., &end),
            (3., &end),
        ] {
            assert_eq!(
                &query.evaluate(AutomationQueryTime::new(time).unwrap()).unwrap(),
                expected
            );
        }
        let before = property.clone();
        assert!(property.write_channels(a, &[(0, 0.5)], InterpolationType::Linear).is_err());
        assert!(property
            .set_channel_keyframe(0, Keyframe::linear(a, AnimationChannelValue::Number(0.)))
            .is_err());
        assert!(property.write_value(halfway, mid, InterpolationType::Bezier).is_err());
        assert_eq!(property, before);
        let key = property.keyframe_at(a).unwrap();
        property
            .set_exact_keyframe(Keyframe {
                id: key.id,
                ..Keyframe::from_preset(a, start.clone(), InterpolationType::Hold)
            })
            .unwrap();
        assert_eq!(property.evaluate(halfway), start);
        assert_eq!(property.evaluate(b), end);
        assert_eq!(property.keyframe_at(a).unwrap().id, key.id);
    }

    #[test]
    fn topology_edits_hold_until_the_next_key_and_neighbours_cannot_collide() {
        let points = |ids: [u32; 3]| {
            MaskCorrespondencePoints::new(vec![
                point(ids[0], 0.0, 0.0),
                point(ids[1], 0.25, 0.25),
                point(ids[2], 0.5, 0.5),
            ])
            .unwrap()
        };
        let left = points([1, 2, 3]);
        for changed in [
            points([2, 1, 3]),
            points([1, 2, 9]),
            left.with_inserted_midpoint().unwrap(),
        ] {
            assert_eq!(left.interpolate(&changed, 0.99), left);
        }
        let right = MaskCorrespondencePoints::new(vec![
            point(1, 0.125, 0.125),
            point(2, 0.875, 0.875),
            point(3, 0., 0.),
        ])
        .unwrap();
        let mid = left.interpolate(&right, 0.5);
        assert_eq!(mid.points()[1].source, 0.5625);
        assert_eq!(mid.points()[2].destination, 0.75);
    }

    #[test]
    fn correspondence_validation_refuses_ambiguous_identity_and_crossing_pairs() {
        assert_eq!(
            MaskCorrespondencePoints::new(vec![point(4, 0.1, 0.2), point(4, 0.2, 0.4)]),
            Err(MaskCorrespondenceError::InvalidIdentity(4))
        );
        assert_eq!(
            MaskCorrespondencePoints::new(vec![point(2, 1.0, 0.2)]),
            Err(MaskCorrespondenceError::InvalidPosition(2))
        );
        let crossing = vec![
            point(1, 0.1, 0.1),
            point(2, 0.2, 0.3),
            point(3, 0.3, 0.2),
            point(4, 0.4, 0.4),
        ];
        assert_eq!(
            MaskCorrespondencePoints::new(crossing.clone()),
            Err(MaskCorrespondenceError::CrossingPairs)
        );
        assert!(serde_json::from_value::<MaskCorrespondencePoints>(
            serde_json::to_value(crossing).unwrap()
        )
        .is_err());
    }
}
