//! Immutable transfer curves whose input coordinate is independent of time.

use serde::{de, Deserialize, Deserializer, Serialize, Serializer};

use crate::{
    AuthoringFootprint, AuthoringFootprintCollector, AuthoringFootprintError, AuthoringSnapshot,
};

/// One control point in the provider's input and output units.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[repr(C)]
pub struct ParametricPoint {
    pub x: f64,
    pub y: f64,
}

/// Edit one point in a current curve. An existing point is addressed by its
/// exact authored coordinates so a delayed edit cannot target a different knot.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum ParametricPointEdit {
    Insert {
        point: ParametricPoint,
    },
    Move {
        from: ParametricPoint,
        to: ParametricPoint,
    },
    Remove {
        point: ParametricPoint,
    },
}

/// Immutable multi-channel curve shape. Each channel is ordered by exact X.
/// A history snapshot shares the shape until a parameter transaction replaces it.
#[derive(Debug, Clone, PartialEq)]
pub struct ParametricCurves(AuthoringSnapshot<Curves>);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Curves {
    domain: [f64; 2],
    channels: Vec<Vec<ParametricPoint>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ParametricCurveError {
    #[error("parametric curve input domain requires finite increasing endpoints")]
    Domain,
    #[error("parametric curves require at least one channel")]
    NoChannels,
    #[error("parametric curve has no channel {0}")]
    Channel(usize),
    #[error("the selected point in parametric curve channel {0} changed")]
    StalePoint(usize),
    #[error(
        "parametric curve channel {channel} has an invalid point or interval at index {point}"
    )]
    Point { channel: usize, point: usize },
}

impl ParametricCurves {
    pub fn new(
        domain: [f64; 2],
        channels: Vec<Vec<ParametricPoint>>,
    ) -> Result<Self, ParametricCurveError> {
        let [min, max] = domain;
        if !min.is_finite() || !max.is_finite() || max <= min || !(max - min).is_finite() {
            return Err(ParametricCurveError::Domain);
        }
        if channels.is_empty() {
            return Err(ParametricCurveError::NoChannels);
        }
        for (channel, curve) in channels.iter().enumerate() {
            for (point, knot) in curve.iter().enumerate() {
                if !knot.x.is_finite()
                    || !knot.y.is_finite()
                    || point.checked_sub(1).is_some_and(|previous| {
                        let previous = curve[previous];
                        let span = knot.x - previous.x;
                        span <= 0.0 || !span.is_finite() || !secant(previous, *knot).is_finite()
                    })
                {
                    return Err(ParametricCurveError::Point { channel, point });
                }
            }
        }
        Ok(Self(AuthoringSnapshot::new(Curves { domain, channels })))
    }

    /// The nominal input interval. Controls and evaluation can extend past it.
    pub fn domain(&self) -> [f64; 2] {
        self.0.domain
    }

    /// Ordered authored control points for each channel.
    pub fn channels(&self) -> &[Vec<ParametricPoint>] {
        &self.0.channels
    }

    /// Apply a point edit without projecting or changing any other point.
    pub fn edit_point(
        &self,
        channel: usize,
        edit: ParametricPointEdit,
    ) -> Result<Self, ParametricCurveError> {
        let points = self.channels().get(channel).ok_or(ParametricCurveError::Channel(channel))?;
        let locate = |point: ParametricPoint| points.partition_point(|other| other.x < point.x);
        let (from, to) = match edit {
            ParametricPointEdit::Insert { point } => (None, Some(point)),
            ParametricPointEdit::Move { from, to } => (Some(from), Some(to)),
            ParametricPointEdit::Remove { point } => (Some(point), None),
        };
        let remove = from
            .map(|point| {
                let index = locate(point);
                (points.get(index) == Some(&point))
                    .then_some(index)
                    .ok_or(ParametricCurveError::StalePoint(channel))
            })
            .transpose()?;
        if from == to {
            return Ok(self.clone());
        }
        let mut channels = self.channels().to_vec();
        let points = &mut channels[channel];
        if let Some(index) = remove {
            points.remove(index);
        }
        if let Some(point) = to {
            let index = points.partition_point(|other| other.x < point.x);
            points.insert(index, point);
        }
        Self::new(self.domain(), channels)
    }

    /// Evaluate a channel without allocating, locking, or clamping HDR inputs.
    /// Interior tangents preserve monotonicity. Outside the knots the closest
    /// endpoint tangent continues the curve.
    pub fn evaluate(&self, channel: usize, x: f64) -> Option<f64> {
        if !x.is_finite() {
            return None;
        }
        let knots = self.channels().get(channel)?;
        let [first, second, ..] = knots.as_slice() else {
            return Some(knots.first().map_or(0.0, |point| point.y));
        };
        if knots.len() == 2 {
            // Identity and affine curves need no search or cubic basis.
            let value = if x == second.x {
                second.y
            } else if x > second.x {
                affine(*first, *second, *second, x)
            } else if x == first.x {
                first.y
            } else {
                affine(*first, *second, *first, x)
            };
            return value.is_finite().then_some(value);
        }
        let index = knots.partition_point(|point| point.x < x);
        let value = if let Some(point) = knots.get(index).filter(|point| point.x == x) {
            point.y
        } else if index == 0 {
            affine(*first, *second, *first, x)
        } else if index == knots.len() {
            let a = knots[index - 2];
            let b = knots[index - 1];
            affine(a, b, b, x)
        } else {
            let a = knots[index - 1];
            let b = knots[index];
            let span = b.x - a.x;
            let rise = b.y - a.y;
            let slope = rise / span;
            let left = if index >= 2 {
                interior_slope(knots[index - 2], a, b)
            } else {
                slope
            };
            let right = knots.get(index + 1).map_or(slope, |next| interior_slope(a, b, *next));
            let t = (x - a.x) / span;
            // Express Hermite in terms of the change from a and scale the
            // tangents by their basis before multiplying by the span.
            let u = 1.0 - t;
            let correction = (left * (u * u * t) - right * (u * t * t)) * span;
            (t * t * (3.0 - 2.0 * t)).mul_add(rise, a.y) + correction
        };
        value.is_finite().then_some(value)
    }
}

fn secant(a: ParametricPoint, b: ParametricPoint) -> f64 {
    (b.y - a.y) / (b.x - a.x)
}

fn affine(a: ParametricPoint, b: ParametricPoint, origin: ParametricPoint, x: f64) -> f64 {
    let rise = b.y - a.y;
    if rise == 0.0 {
        return origin.y;
    }
    let span = b.x - a.x;
    let offset = x - origin.x;
    let t = if offset.is_finite() {
        offset / span
    } else {
        x / span - origin.x / span
    };
    if t.is_finite() {
        t.mul_add(rise, origin.y)
    } else {
        secant(a, b).mul_add(offset, origin.y)
    }
}

/// Weighted harmonic mean of the adjoining secants. Scaling by the smaller
/// magnitude avoids reciprocating a potentially subnormal slope.
fn interior_slope(a: ParametricPoint, b: ParametricPoint, c: ParametricPoint) -> f64 {
    let left = secant(a, b);
    let right = secant(b, c);
    if left == 0.0 || right == 0.0 || left.is_sign_positive() != right.is_sign_positive() {
        return 0.0;
    }
    let before = b.x - a.x;
    let after = c.x - b.x;
    let scale = before.max(after);
    let before = before / scale;
    let after = after / scale;
    let weight = (before + 2.0 * after) / (3.0 * (before + after));
    let smaller = left.abs().min(right.abs()).copysign(left);
    smaller / (weight * (smaller / left) + (1.0 - weight) * (smaller / right))
}

impl Serialize for ParametricCurves {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ParametricCurves {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let Curves { domain, channels } = Curves::deserialize(deserializer)?;
        Self::new(domain, channels).map_err(de::Error::custom)
    }
}

impl AuthoringFootprint for ParametricCurves {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        collector.collect(&self.0)
    }
}

impl AuthoringFootprint for Curves {
    fn collect_authoring_footprint(
        &self,
        collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        collector.collect(&self.channels)
    }
}

impl AuthoringFootprint for ParametricPoint {
    fn collect_authoring_footprint(
        &self,
        _collector: &mut AuthoringFootprintCollector,
    ) -> Result<(), AuthoringFootprintError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animated_point_write_edits_the_sampled_shape_and_preserves_the_key_identity() {
        use crate::automation::{
            AutomationQueryTime, InterpolationType, ParameterValueWrite, PreparedPropertyQuery,
            PropertyBag, PropertyDescriptor, PropertyValue,
        };
        use crate::{Rational, TimeScale, TimelineTime};

        let start = TimelineTime::ZERO;
        let end = TimelineTime::new(1001, 24_000).unwrap();
        let base = ParametricPoint { x: 0.0, y: 0.0 };
        let from = ParametricPoint { x: 0.5, y: 2.0 };
        let to = ParametricPoint { x: from.x.next_up(), y: 4.0 };
        let shape = |point| {
            PropertyValue::ParametricCurves(
                ParametricCurves::new([0.0, 1.0], vec![vec![point], vec![]]).unwrap(),
            )
        };
        let descriptor = PropertyDescriptor::new("lookup", "Lookup", shape(base));
        assert!(!descriptor.schema.is_animatable);
        let mut bag = PropertyBag::default();
        bag.define(descriptor.with_animatable(true));
        bag.enable_animation("lookup", start).unwrap();
        bag.write_value("lookup", end, shape(from), InterpolationType::Hold).unwrap();
        let id = bag.property("lookup").unwrap().keyframe_at(end).unwrap().id;
        let write = ParameterValueWrite::ParametricPoint {
            parameter: bag.address_for_path("lookup").unwrap(),
            channel: 0,
            edit: ParametricPointEdit::Move { from, to },
        };
        assert!(bag.prepare_parameter_write(&write, start).is_err());
        let edit = bag.prepare_parameter_write(&write, end).unwrap().unwrap();
        bag.apply_mutation(edit).unwrap();

        let stored = serde_json::to_vec(&bag).unwrap();
        let restored: PropertyBag = serde_json::from_slice(&stored).unwrap();
        restored.validate().unwrap();
        let property = restored.property("lookup").unwrap();
        assert_eq!(property.keyframe_at(end).unwrap().id, id);
        assert_eq!(property.evaluate(start), shape(base));
        assert_eq!(property.evaluate(end), shape(to));

        let rate = Rational::new(24_000, 1001);
        let query = PreparedPropertyQuery::prepare(property, TimeScale::new(24_000, 1001).unwrap())
            .unwrap();
        let frame = end.to_frame_coordinate(rate).unwrap();
        assert_eq!(query.key_times(), &[0.0, frame]);
        for (frame, expected) in [(frame.next_down(), shape(base)), (frame, shape(to))] {
            assert_eq!(
                query.evaluate(AutomationQueryTime::new(frame).unwrap()).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn parametric_keys_reject_numeric_edits_and_shape_schema_changes() {
        use crate::automation::{
            AnimatedProperty, AnimationChannelValue, InterpolationType, Keyframe,
            PropertyDescriptor, PropertyValue,
        };
        use crate::TimelineTime;

        let initial = ParametricCurves::new([0.0, 1.0], vec![vec![]]).unwrap();
        let descriptor = PropertyDescriptor::new(
            "lookup",
            "Lookup",
            PropertyValue::ParametricCurves(initial.clone()),
        )
        .with_animatable(true);
        let mut property = AnimatedProperty::from_descriptor(descriptor);
        property.enable_animation(TimelineTime::ZERO).unwrap();
        let previous = property.clone();
        let other_domain = ParametricCurves::new([0.0, 2.0], vec![vec![]]).unwrap();
        let other_channels = ParametricCurves::new([0.0, 1.0], vec![vec![], vec![]]).unwrap();
        for invalid in [other_domain, other_channels] {
            let key = Keyframe::from_preset(
                TimelineTime::ONE,
                AnimationChannelValue::ParametricCurves(invalid),
                InterpolationType::Hold,
            );
            assert!(property.set_channel_keyframe(0, key).is_err());
        }
        assert!(property
            .write_channels(TimelineTime::ONE, &[(0, 1.0)], InterpolationType::Hold)
            .is_err());
        assert!(property
            .write_value(
                TimelineTime::ONE,
                PropertyValue::ParametricCurves(initial),
                InterpolationType::Linear
            )
            .is_err());
        assert_eq!(property, previous);
    }

    #[test]
    fn point_write_uses_current_curve_and_preserves_adjacent_double_precision_knots() {
        use crate::automation::{
            AnimationParameterAddress, ParameterValueWrite, PropertyBag, PropertyDescriptor,
            PropertyValue,
        };
        use crate::TimelineTime;

        let first = ParametricPoint { x: 0.5, y: -2.0 };
        let next = ParametricPoint { x: first.x.next_up(), y: first.y.next_up() };
        let curves = ParametricCurves::new([0.0, 1.0], vec![vec![first, next], vec![]]).unwrap();
        let mut bag = PropertyBag::default();
        bag.define(PropertyDescriptor::new(
            "lookup",
            "Lookup",
            PropertyValue::ParametricCurves(curves),
        ));
        let property = bag.property("lookup").unwrap();
        let parameter = AnimationParameterAddress {
            animation_track_id: property.track_id,
            parameter_id: property.descriptor.parameter_id().clone(),
        };
        let write = |channel, edit| ParameterValueWrite::ParametricPoint {
            parameter: parameter.clone(),
            channel,
            edit,
        };
        let hdr = ParametricPoint { x: 4.0, y: -3.0 };
        let moved = ParametricPoint { y: 1.25, ..first };
        let edit = write(0, ParametricPointEdit::Move { from: first, to: moved });
        for write in [
            write(1, ParametricPointEdit::Insert { point: hdr }),
            edit.clone(),
        ] {
            let mutation = bag.prepare_parameter_write(&write, TimelineTime::ONE).unwrap().unwrap();
            bag.apply_mutation(mutation).unwrap();
        }
        let PropertyValue::ParametricCurves(edited) =
            bag.property("lookup").unwrap().static_value()
        else {
            panic!("edited curve type");
        };
        assert_eq!(edited.channels(), &[vec![moved, next], vec![hdr]]);
        assert_eq!(edited.channels()[0][1].x.to_bits(), next.x.to_bits());
        assert!(bag.prepare_parameter_write(&edit, TimelineTime::ZERO).is_err());
        let collision = write(
            0,
            ParametricPointEdit::Move {
                from: moved,
                to: ParametricPoint { x: next.x, ..moved },
            },
        );
        assert!(bag.prepare_parameter_write(&collision, TimelineTime::ZERO).is_err());
        let remove = write(1, ParametricPointEdit::Remove { point: hdr });
        let mutation = bag.prepare_parameter_write(&remove, TimelineTime::ZERO).unwrap().unwrap();
        bag.apply_mutation(mutation).unwrap();
        let PropertyValue::ParametricCurves(edited) =
            bag.property("lookup").unwrap().static_value()
        else {
            panic!("edited curve type");
        };
        assert_eq!(edited.channels(), &[vec![moved, next], vec![]]);
    }

    #[test]
    fn parametric_curves_preserve_knots_hdr_and_channel_boundaries() {
        let curves = ParametricCurves::new(
            [0.0, 1.0],
            vec![
                vec![
                    ParametricPoint { x: -0.5, y: -1.0 },
                    ParametricPoint { x: 0.25, y: 0.5 },
                    ParametricPoint { x: 1.0, y: 0.625 },
                ],
                vec![ParametricPoint { x: 0.25, y: 3.0 }],
                vec![],
                vec![
                    ParametricPoint { x: 0.0, y: 0.0 },
                    ParametricPoint { x: 1.0, y: 1.0 },
                ],
            ],
        )
        .unwrap();
        assert_eq!(curves.evaluate(0, 0.25), Some(0.5));
        assert_eq!(curves.evaluate(0, -1.0), Some(-2.0));
        assert_eq!(curves.evaluate(1, 2.0), Some(3.0));
        assert_eq!(curves.evaluate(2, 2.0), Some(0.0));
        assert_eq!(curves.evaluate(3, -2.0), Some(-2.0));
        assert_eq!(curves.evaluate(3, 4.0), Some(4.0));
        assert_eq!(curves.evaluate(4, 0.0), None);
        assert_eq!(curves.evaluate(0, f64::INFINITY), None);
        let mut previous = -1.0;
        for step in 1..=128 {
            let value = curves.evaluate(0, -0.5 + 1.5 * f64::from(step) / 128.0).unwrap();
            assert!(value >= previous && value <= 0.625);
            previous = value;
        }
        assert!(curves.0.shares_root_with(&curves.clone().0));
    }

    #[test]
    fn parametric_curves_reject_invalid_domain_and_ambiguous_knots_on_load() {
        assert_eq!(
            ParametricCurves::new([1.0, 1.0], vec![vec![]]),
            Err(ParametricCurveError::Domain)
        );
        assert_eq!(
            ParametricCurves::new([0.0, 1.0], vec![]),
            Err(ParametricCurveError::NoChannels)
        );
        let duplicates =
            r#"{"domain":[0.0,1.0],"channels":[[{"x":0.5,"y":0.0},{"x":0.5,"y":1.0}]]}"#;
        assert!(serde_json::from_str::<ParametricCurves>(duplicates).is_err());
        let non_finite = vec![vec![ParametricPoint { x: 0.25, y: f64::NAN }]];
        assert_eq!(
            ParametricCurves::new([0.0, 1.0], non_finite),
            Err(ParametricCurveError::Point { channel: 0, point: 0 })
        );
    }

    #[test]
    fn parametric_affine_curve_keeps_representable_values_with_an_underflowing_secant() {
        let span = 2.0_f64.powi(900);
        let rise = 2.0_f64.powi(-900);
        let curves = ParametricCurves::new(
            [0.0, 1.0],
            vec![vec![
                ParametricPoint { x: 0.0, y: 0.0 },
                ParametricPoint { x: span, y: rise },
            ]],
        )
        .unwrap();
        assert_eq!(curves.evaluate(0, span / 2.0), Some(rise / 2.0));
        assert_eq!(curves.evaluate(0, span * 2.0), Some(rise * 2.0));
    }
}
