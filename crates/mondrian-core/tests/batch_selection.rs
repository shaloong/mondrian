//! Public complete-key set edits, including independent channel keys and exact translation.
use glam::Vec2;
use mondrian_core::automation::{
    AnimationChannelValue, InterpolationType, Keyframe, PropertyBag, PropertyDescriptor,
    PropertyMutation, PropertyValue,
};
use mondrian_core::{KeyframeId, TimelineTime};

#[test]
fn complete_key_batch_removal_rejects_independent_channels_and_preserves_last_value() {
    let mut bag = PropertyBag::default();
    bag.define(PropertyDescriptor::new(
        "position",
        "Position",
        PropertyValue::Vec2(Vec2::ZERO),
    ));
    let mut ids = Vec::new();
    for index in 0..3 {
        let key = Keyframe::linear(
            TimelineTime::new(index, 1).expect("time"),
            PropertyValue::Vec2(Vec2::new(index as f32, index as f32 * 2.0)),
        );
        ids.push(key.id);
        bag.apply_mutation(PropertyMutation::SetKeyframe {
            path: "position".into(),
            keyframe: key,
        })
        .expect("seed");
    }
    let original = bag.clone();
    let retain_time = TimelineTime::new(3, 2).expect("retention");
    for invalid in [
        vec![],
        vec![ids[0], ids[0]],
        vec![ids[0], KeyframeId::new()],
    ] {
        assert!(bag
            .apply_mutation(PropertyMutation::RemoveKeyframes {
                path: "position".into(),
                keyframe_ids: invalid,
                retain_time
            })
            .is_err());
        assert_eq!(bag, original);
    }
    let mut independent = original.clone();
    let independent_key = Keyframe::linear(
        TimelineTime::new(3, 1).expect("independent time"),
        AnimationChannelValue::Number(9.0),
    );
    let incomplete_id = independent_key.id;
    independent
        .apply_mutation(PropertyMutation::SetChannelKeyframe {
            path: "position".into(),
            channel_index: 1,
            keyframe: independent_key,
        })
        .expect("independent component");
    let before = independent.clone();
    assert!(independent
        .apply_mutation(PropertyMutation::RemoveKeyframes {
            path: "position".into(),
            keyframe_ids: vec![ids[0], incomplete_id],
            retain_time,
        })
        .is_err());
    assert_eq!(
        independent, before,
        "a complete valid first key cannot leak through a rejected batch"
    );
    let retained = bag.evaluate("position", retain_time).expect("original evaluation");
    bag.apply_mutation(
        PropertyMutation::RemoveKeyframes {
            path: "nested.position".into(),
            keyframe_ids: ids,
            retain_time,
        }
        .map_path(|path| path.trim_start_matches("nested.").to_owned()),
    )
    .expect("mapped batch");
    let property = bag.property("position").expect("property");
    property.validate().expect("unkeyed contract");
    assert!(property.channels().iter().all(|channel| channel.keyframes().is_empty()));
    assert_eq!(
        bag.evaluate("position", TimelineTime::ZERO).expect("unkeyed"),
        retained
    );
    let reopened: PropertyBag =
        serde_json::from_slice(&serde_json::to_vec(&bag).expect("serialize")).expect("reopen");
    assert_eq!(reopened, bag);
}

#[test]
fn selected_key_translation_preserves_large_integer_values_and_exact_times() {
    let mut bag = PropertyBag::default();
    bag.define(PropertyDescriptor::new(
        "counter",
        "Counter",
        PropertyValue::Int(0),
    ));
    let base = 1_i64 << 54;
    let mut keys = Vec::new();
    for (offset, value) in [
        (0, (1_i64 << 60) + 37),
        (1, i64::MIN + 17),
        (4, i64::MAX - 31),
    ] {
        let key = Keyframe::from_preset(
            TimelineTime::new(base + offset, 1).expect("exact time"),
            PropertyValue::Int(value),
            InterpolationType::Hold,
        );
        keys.push(key.clone());
        bag.apply_mutation(PropertyMutation::SetKeyframe { path: "counter".into(), keyframe: key })
            .expect("seed");
    }
    let original = bag.clone();
    let selected = vec![keys[1].id, keys[0].id];
    bag.apply_mutation(
        PropertyMutation::ShiftKeyframes {
            path: "nested.counter".into(),
            keyframe_ids: selected.clone(),
            delta: TimelineTime::ONE,
        }
        .map_path(|path| path.trim_start_matches("nested.").to_owned()),
    )
    .expect("move selected neighbors together");
    let property = bag.property("counter").expect("counter");
    for (index, key) in keys.iter().enumerate() {
        let changed = property.keyframe_by_id(key.id).expect("identity retained");
        assert_eq!(changed.value, key.value);
        assert_eq!(
            changed.time,
            key.time
                .checked_add(if index < 2 {
                    TimelineTime::ONE
                } else {
                    TimelineTime::ZERO
                })
                .expect("expected")
        );
    }
    let changed = bag.clone();
    for (ids, delta) in [
        (
            selected.clone(),
            TimelineTime::new(3, 1).expect("collision delta"),
        ),
        (vec![], TimelineTime::ZERO),
        (vec![keys[0].id, keys[0].id], TimelineTime::ZERO),
        (vec![keys[0].id, KeyframeId::new()], TimelineTime::ZERO),
    ] {
        assert!(bag
            .apply_mutation(PropertyMutation::ShiftKeyframes {
                path: "counter".into(),
                keyframe_ids: ids,
                delta
            })
            .is_err());
        assert_eq!(bag, changed);
    }
    bag.apply_mutation(PropertyMutation::ShiftKeyframes {
        path: "counter".into(),
        keyframe_ids: selected,
        delta: TimelineTime::new(-1, 1).expect("reverse"),
    })
    .expect("reverse exact translation");
    assert_eq!(bag, original);
    let reopened: PropertyBag =
        serde_json::from_slice(&serde_json::to_vec(&changed).expect("serialize")).expect("reopen");
    assert_eq!(reopened, changed);
}

#[test]
fn selected_key_translation_rejects_second_channel_collision_and_incomplete_keys_atomically() {
    let mut bag = PropertyBag::default();
    bag.define(PropertyDescriptor::new(
        "position",
        "Position",
        PropertyValue::Vec2(Vec2::ZERO),
    ));
    let mut ids = Vec::new();
    for index in [0, 1, 4] {
        let key = Keyframe::linear(
            TimelineTime::new(index, 1).expect("time"),
            PropertyValue::Vec2(Vec2::new(index as f32, index as f32 * 2.0)),
        );
        ids.push(key.id);
        bag.apply_mutation(PropertyMutation::SetKeyframe {
            path: "position".into(),
            keyframe: key,
        })
        .expect("seed");
    }
    let independent = Keyframe::linear(
        TimelineTime::new(3, 1).expect("time"),
        AnimationChannelValue::Number(99.0),
    );
    let independent_id = independent.id;
    bag.apply_mutation(PropertyMutation::SetChannelKeyframe {
        path: "position".into(),
        channel_index: 1,
        keyframe: independent,
    })
    .expect("independent key");
    let original = bag.clone();
    for selection in [vec![ids[1], ids[0]], vec![ids[0], independent_id]] {
        assert!(bag
            .apply_mutation(PropertyMutation::ShiftKeyframes {
                path: "position".into(),
                keyframe_ids: selection,
                delta: TimelineTime::new(2, 1).expect("delta")
            })
            .is_err());
        assert_eq!(
            bag, original,
            "first-channel changes cannot escape second-channel refusal"
        );
    }
}

#[test]
fn exact_curve_selected_translation_normalizes_constraints_and_refuses_overflow() {
    use mondrian_core::{
        ExactAutomationCurve, ExactAutomationKeyframe, InterpolationType, ParameterId,
    };
    for mode in [
        InterpolationType::AutoBezier,
        InterpolationType::ContinuousBezier,
    ] {
        let mut curve =
            ExactAutomationCurve::new(ParameterId::new_static("test.group"), 0.0).expect("curve");
        for (time, value) in [(0, 0.0), (1, 4.0), (4, -2.0)] {
            curve
                .set_keyframe(ExactAutomationKeyframe::linear(
                    TimelineTime::new(time, 1).expect("time"),
                    value,
                ))
                .expect("seed");
        }
        let ids = curve.keyframes.iter().map(|key| key.id).collect::<Vec<_>>();
        for id in &ids {
            curve.set_keyframe_interpolation(*id, mode).expect("constraint");
        }
        let before = curve.clone();
        curve
            .shift_keyframes(&[ids[1], ids[0]], TimelineTime::ONE)
            .expect("translate neighbors together");
        curve.validate().expect("constraints");
        for key in &before.keyframes {
            let shifted =
                curve.keyframes.iter().find(|other| other.id == key.id).expect("identity");
            assert_eq!(shifted.value.to_bits(), key.value.to_bits());
            assert_eq!(shifted.tangent_mode, key.tangent_mode);
        }
        let moved = curve.clone();
        assert!(curve
            .shift_keyframes(&ids[..2], TimelineTime::new(3, 1).expect("collision"))
            .is_err());
        assert_eq!(curve, moved);
    }
    let mut curve =
        ExactAutomationCurve::new(ParameterId::new_static("test.overflow"), 1.0).expect("curve");
    for time in [1, i64::MAX] {
        curve
            .set_keyframe(ExactAutomationKeyframe::linear(
                TimelineTime::new(time, 1).expect("time"),
                0.0,
            ))
            .expect("seed");
    }
    let ids = curve.keyframes.iter().map(|key| key.id).collect::<Vec<_>>();
    let before = curve.clone();
    assert!(curve.shift_keyframes(&ids, TimelineTime::ONE).is_err());
    assert_eq!(curve, before);
}

#[test]
fn selected_value_command_preserves_wide_integers_identity_and_codec() {
    use mondrian_core::automation::{
        ParameterInvalidValuePolicy, ParameterNumericContract, ParameterUnit,
    };
    let numeric = ParameterNumericContract::closed(
        i64::MIN as f64,
        i64::MAX as f64,
        Some(1.0),
        ParameterInvalidValuePolicy::Reject,
    )
    .expect("integer contract");
    let mut bag = PropertyBag::default();
    bag.define(
        PropertyDescriptor::new("counter", "Counter", PropertyValue::Int(0))
            .with_numeric_contract(ParameterUnit::Unitless, numeric),
    );
    let mut keys = Vec::new();
    for (time, value) in [
        (1, (1_i64 << 54) + 1),
        (2, (1_i64 << 54) + 3),
        (3, i64::MAX),
    ] {
        let key = Keyframe::from_preset(
            TimelineTime::new(time, 7).expect("exact time"),
            PropertyValue::Int(value),
            InterpolationType::Hold,
        );
        keys.push(key.clone());
        bag.apply_mutation(PropertyMutation::SetKeyframe { path: "counter".into(), keyframe: key })
            .expect("seed");
    }
    let command = PropertyMutation::OffsetKeyframeValues {
        path: "nested.counter".into(),
        channel_index: 0,
        keyframe_ids: vec![keys[1].id, keys[0].id],
        delta: 1.0,
        steps: 1,
    }
    .map_path(|path| path.trim_start_matches("nested.").to_owned());
    assert_eq!(command.path(), "counter");
    bag.apply_mutation(command).expect("common exact offset");
    let property = bag.property("counter").expect("counter");
    for (index, key) in keys.iter().enumerate() {
        let changed = property.keyframe_by_id(key.id).expect("identity retained");
        assert_eq!(changed.time, key.time);
        let PropertyValue::Int(value) = key.value else {
            panic!("integer source")
        };
        assert_eq!(
            changed.value,
            PropertyValue::Int(if index < 2 { value + 1 } else { value })
        );
    }
    let before = bag.clone();
    bag.apply_mutation(PropertyMutation::OffsetKeyframeValues {
        path: "counter".into(),
        channel_index: 0,
        keyframe_ids: keys.iter().map(|key| key.id).collect(),
        delta: f64::MAX,
        steps: 5,
    })
    .expect("common boundary no-op");
    assert_eq!(bag, before);
    let reopened: PropertyBag =
        serde_json::from_slice(&serde_json::to_vec(&bag).expect("serialize")).expect("reopen");
    assert_eq!(reopened, bag);
}

#[test]
fn selected_value_command_scopes_channel_and_rejects_incomplete_selection_atomically() {
    use mondrian_core::automation::{
        ParameterInvalidValuePolicy, ParameterNumericContract, ParameterUnit,
    };
    let numeric =
        ParameterNumericContract::closed(0.0, 1.0, Some(0.1), ParameterInvalidValuePolicy::Reject)
            .expect("bounded contract");
    let mut bag = PropertyBag::default();
    bag.define(
        PropertyDescriptor::new("position", "Position", PropertyValue::Vec2(Vec2::ZERO))
            .with_numeric_contract(ParameterUnit::Normalized, numeric),
    );
    let mut keys = Vec::new();
    for (time, x, y) in [(1, 0.25, 0.125), (2, 0.75, 0.875)] {
        let key = Keyframe::linear(
            TimelineTime::new(time, 7).expect("exact time"),
            PropertyValue::Vec2(Vec2::new(x, y)),
        );
        keys.push(key.clone());
        bag.apply_mutation(PropertyMutation::SetKeyframe {
            path: "position".into(),
            keyframe: key,
        })
        .expect("seed");
    }
    bag.apply_mutation(PropertyMutation::OffsetKeyframeValues {
        path: "position".into(),
        channel_index: 0,
        keyframe_ids: keys.iter().map(|key| key.id).collect(),
        delta: 0.125,
        steps: 5,
    })
    .expect("common boundary");
    let property = bag.property("position").expect("position");
    for (index, key) in keys.iter().enumerate() {
        let changed = property.keyframe_by_id(key.id).expect("identity");
        assert_eq!(changed.time, key.time);
        let PropertyValue::Vec2(original) = key.value else {
            panic!("vector source")
        };
        assert_eq!(
            changed.value,
            PropertyValue::Vec2(Vec2::new(if index == 0 { 0.5 } else { 1.0 }, original.y))
        );
    }
    let independent = Keyframe::linear(
        TimelineTime::new(3, 7).expect("time"),
        AnimationChannelValue::Number(0.5),
    );
    let independent_id = independent.id;
    bag.apply_mutation(PropertyMutation::SetChannelKeyframe {
        path: "position".into(),
        channel_index: 1,
        keyframe: independent,
    })
    .expect("independent channel");
    let before = bag.clone();
    for (ids, channel, delta, steps) in [
        (vec![], 0, 0.0, 0),
        (vec![keys[0].id, keys[0].id], 0, 0.0, 0),
        (vec![keys[0].id, KeyframeId::new()], 0, 0.0, 0),
        (vec![keys[0].id, independent_id], 0, 0.125, 1),
        (vec![keys[0].id], 2, 0.125, 1),
        (vec![keys[0].id], 0, f64::NAN, 0),
    ] {
        assert!(bag
            .apply_mutation(PropertyMutation::OffsetKeyframeValues {
                path: "position".into(),
                channel_index: channel,
                keyframe_ids: ids,
                delta,
                steps
            })
            .is_err());
        assert_eq!(bag, before, "rejected command must retain every channel");
    }
    let reopened: PropertyBag =
        serde_json::from_slice(&serde_json::to_vec(&bag).expect("serialize")).expect("reopen");
    assert_eq!(reopened, bag);
}

#[test]
fn selected_value_command_preserves_finite_overshoot_and_refuses_nonfinite_controls() {
    use mondrian_core::automation::{
        ExactBezierHandle, KeyframeInterpolation, ParameterInvalidValuePolicy,
        ParameterNumericContract, ParameterUnit,
    };
    for scale in [1.0, f64::MAX] {
        let mut bag = PropertyBag::default();
        let numeric =
            ParameterNumericContract::closed(0.0, scale, None, ParameterInvalidValuePolicy::Reject)
                .expect("bounded contract");
        bag.define(
            PropertyDescriptor::new("gain", "Gain", PropertyValue::Double(0.0))
                .with_numeric_contract(ParameterUnit::Normalized, numeric),
        );
        let mut left = Keyframe::linear(TimelineTime::ZERO, PropertyValue::Double(scale * 0.25));
        left.interp_out = KeyframeInterpolation::Bezier(ExactBezierHandle {
            time_offset: TimelineTime::ONE_THIRD,
            value_offset: scale * 0.5,
        });
        let right = Keyframe::linear(TimelineTime::ONE, PropertyValue::Double(scale * 0.5));
        let ids = vec![left.id, right.id];
        for keyframe in [right, left] {
            bag.apply_mutation(PropertyMutation::SetKeyframe { path: "gain".into(), keyframe })
                .expect("legal authored control");
        }
        let before = bag.clone();
        let result = bag.apply_mutation(PropertyMutation::OffsetKeyframeValues {
            path: "gain".into(),
            channel_index: 0,
            keyframe_ids: ids.clone(),
            delta: scale * 0.5,
            steps: 1,
        });
        if scale == 1.0 {
            result.expect("finite visual overshoot remains legal beyond key bounds");
            let key =
                &bag.property("gain").expect("gain").channel(0).expect("channel").keyframes()[0];
            assert_eq!(
                key.interp_out,
                before
                    .property("gain")
                    .expect("original gain")
                    .channel(0)
                    .expect("original channel")
                    .keyframes()[0]
                    .interp_out
            );
            assert_eq!(
                bag.evaluate("gain", TimelineTime::ZERO),
                Some(PropertyValue::Double(0.75))
            );
        } else {
            assert!(
                result.is_err(),
                "finite keys cannot admit a nonfinite absolute control"
            );
            assert_eq!(
                bag, before,
                "refused controls cannot publish selected values"
            );
            bag.apply_mutation(PropertyMutation::OffsetKeyframeValues {
                path: "gain".into(),
                channel_index: 0,
                keyframe_ids: ids,
                delta: scale * 0.125,
                steps: 1,
            })
            .expect("legal shared displacement");
        }
        bag.property("gain").expect("gain").validate().expect("control admission");
        let reopened: PropertyBag =
            serde_json::from_slice(&serde_json::to_vec(&bag).expect("serialize")).expect("reopen");
        assert_eq!(reopened, bag);
    }
}

#[test]
fn float_group_uses_representable_inward_bounds_and_rejects_invalid_contracts() {
    use mondrian_core::automation::{ParameterInvalidValuePolicy, ParameterNumericContract};
    let contract =
        ParameterNumericContract::closed(0.1, 0.2, None, ParameterInvalidValuePolicy::Reject)
            .expect("float bounds");
    let values = [PropertyValue::Float(0.125), PropertyValue::Float(0.1875)];
    let shifted = contract
        .offset_scalars(&values, f64::MAX, 5)
        .expect("bounded Float displacement");
    let max = 0.2_f32.next_down();
    assert_eq!(
        shifted,
        vec![
            PropertyValue::Float(max - 0.0625),
            PropertyValue::Float(max)
        ]
    );
    for value in &shifted {
        let PropertyValue::Float(value) = value else {
            panic!("Float group")
        };
        assert!((0.1..=0.2).contains(&f64::from(*value)));
    }
    assert_eq!(
        contract.offset_scalars(&values, 0.0, 5),
        Some(values.to_vec())
    );
    assert!(contract.offset_scalars(&[PropertyValue::Float(0.1)], 0.0, 0).is_some());
    assert!(contract.offset_scalars(&[PropertyValue::Float(0.2)], 0.0, 0).is_none());
    let mut invalid = contract;
    invalid.hard_range.min = f64::NAN;
    assert!(invalid.offset_scalars(&values, 0.0, 0).is_none());
    let unrepresentable = ParameterNumericContract::closed(
        0.125_f64.next_up(),
        0.125_f64.next_up(),
        None,
        ParameterInvalidValuePolicy::Reject,
    )
    .expect("valid Double-only range");
    assert!(unrepresentable.offset_scalars(&[PropertyValue::Float(0.125)], 0.0, 0).is_none());
}

#[test]
fn exact_selected_value_offset_normalizes_constraints_atomically() {
    use mondrian_core::automation::{ParameterInvalidValuePolicy, ParameterNumericContract};
    use mondrian_core::{ExactAutomationCurve, ExactAutomationKeyframe, ParameterId};
    let contract =
        ParameterNumericContract::closed(0.0, 4.0, None, ParameterInvalidValuePolicy::Reject)
            .expect("range");
    for mode in [
        InterpolationType::AutoBezier,
        InterpolationType::ContinuousBezier,
    ] {
        let mut curve =
            ExactAutomationCurve::new(ParameterId::new_static("test.group.values"), 0.0)
                .expect("curve");
        for (time, value) in [(1, 1.0), (2, 2.0), (3, 3.0)] {
            curve
                .set_keyframe(ExactAutomationKeyframe::linear(
                    TimelineTime::new(time, 7).expect("exact time"),
                    value,
                ))
                .expect("seed");
        }
        let ids = curve.keyframes.iter().map(|key| key.id).collect::<Vec<_>>();
        for id in &ids {
            curve.set_keyframe_interpolation(*id, mode).expect("constraint");
        }
        let before = curve.clone();
        for selection in [
            vec![],
            vec![ids[0], ids[0]],
            vec![ids[0], KeyframeId::new()],
        ] {
            assert!(curve.offset_keyframe_values(&selection, contract, 0.0, 0).is_err());
            assert_eq!(curve, before);
        }
        assert!(curve.offset_keyframe_values(&ids, contract, f64::NAN, 0).is_err());
        assert_eq!(curve, before);
        curve.offset_keyframe_values(&ids, contract, 1.0, 5).expect("common boundary");
        curve.validate().expect("constraints");
        for (index, key) in curve.keyframes.iter().enumerate() {
            assert_eq!(key.id, before.keyframes[index].id);
            assert_eq!(key.time, before.keyframes[index].time);
            assert_eq!(key.tangent_mode, before.keyframes[index].tangent_mode);
            assert_eq!(key.value, before.keyframes[index].value + 1.0);
        }
        let edited = curve.clone();
        curve.offset_keyframe_values(&ids, contract, 1.0, 1).expect("bound no-op");
        assert_eq!(curve, edited);
        let reopened: ExactAutomationCurve =
            serde_json::from_slice(&serde_json::to_vec(&curve).expect("encode")).expect("decode");
        assert_eq!(reopened, curve);
    }
}

#[test]
fn selected_interpolation_is_order_independent_preserves_values_and_roundtrips() {
    for mode in [
        InterpolationType::Hold,
        InterpolationType::Linear,
        InterpolationType::Bezier,
        InterpolationType::AutoBezier,
        InterpolationType::ContinuousBezier,
        InterpolationType::EaseIn,
        InterpolationType::EaseOut,
    ] {
        let mut bag = PropertyBag::default();
        bag.define(PropertyDescriptor::new(
            "position",
            "Position",
            PropertyValue::Vec2(Vec2::ZERO),
        ));
        let mut keys = Vec::new();
        for (time, value) in [(0, 0.1_f32), (1, 0.7), (4, -0.2), (7, 0.3)] {
            let key = Keyframe::linear(
                TimelineTime::new(time, 7).expect("exact time"),
                PropertyValue::Vec2(Vec2::new(value, -value)),
            );
            keys.push(key.clone());
            bag.apply_mutation(PropertyMutation::SetKeyframe {
                path: "position".into(),
                keyframe: key,
            })
            .expect("seed");
        }
        let before = bag.clone();
        let ids = vec![keys[1].id, keys[2].id];
        let mut reversed = bag.clone();
        let mutation = PropertyMutation::UpdateKeyframesInterpolation {
            path: "nested.position".into(),
            keyframe_ids: ids.clone(),
            interpolation: mode,
        }
        .map_path(|path| path.trim_start_matches("nested.").to_owned());
        assert_eq!(mutation.path(), "position");
        bag.apply_mutation(mutation).expect("complete preset");
        reversed
            .apply_mutation(PropertyMutation::UpdateKeyframesInterpolation {
                path: "position".into(),
                keyframe_ids: ids.iter().rev().copied().collect(),
                interpolation: mode,
            })
            .expect("reverse selection");
        assert_eq!(
            bag, reversed,
            "selection order must not alter constrained geometry: {mode:?}"
        );
        let property = bag.property("position").expect("position");
        property.validate().expect("normalized constraints");
        for channel in property.channels() {
            for key in channel.keyframes() {
                let old = before.property("position").expect("before").channels()[channel.index]
                    .keyframes()
                    .iter()
                    .find(|old| old.id == key.id)
                    .expect("identity");
                assert_eq!(key.time, old.time);
                assert_eq!(key.value, old.value, "raw channel values remain exact");
                if ids.contains(&key.id) {
                    assert_eq!(
                        mondrian_core::automation::interpolation_mode_from_keyframe(
                            key.interp_in,
                            key.interp_out,
                            key.temporal_flags
                        ),
                        mode
                    );
                } else {
                    assert_eq!(key.temporal_flags, old.temporal_flags);
                }
            }
        }
        let changed = bag.clone();
        bag.apply_mutation(PropertyMutation::UpdateKeyframesInterpolation {
            path: "position".into(),
            keyframe_ids: ids,
            interpolation: mode,
        })
        .expect("same preset");
        assert_eq!(bag, changed, "same complete preset is idempotent: {mode:?}");
        let reopened: PropertyBag =
            serde_json::from_slice(&serde_json::to_vec(&bag).expect("serialize")).expect("reopen");
        assert_eq!(reopened, bag);
    }
}

#[test]
fn selected_interpolation_rejects_incomplete_stale_duplicate_and_schema_without_publication() {
    use mondrian_core::automation::ParameterInterpolation;
    let mut bag = PropertyBag::default();
    let mut descriptor =
        PropertyDescriptor::new("position", "Position", PropertyValue::Vec2(Vec2::ZERO));
    descriptor.schema.allowed_interpolations = vec![ParameterInterpolation::Linear];
    bag.define(descriptor);
    let key = Keyframe::linear(TimelineTime::ZERO, PropertyValue::Vec2(Vec2::new(0.2, 0.7)));
    let id = key.id;
    bag.apply_mutation(PropertyMutation::SetKeyframe { path: "position".into(), keyframe: key })
        .expect("seed");
    let independent = Keyframe::linear(TimelineTime::ONE, AnimationChannelValue::Number(0.3));
    let independent_id = independent.id;
    bag.apply_mutation(PropertyMutation::SetChannelKeyframe {
        path: "position".into(),
        channel_index: 1,
        keyframe: independent,
    })
    .expect("independent");
    let before = bag.clone();
    for (ids, mode) in [
        (vec![], InterpolationType::Linear),
        (vec![id, id], InterpolationType::Linear),
        (vec![id, KeyframeId::new()], InterpolationType::Linear),
        (vec![id, independent_id], InterpolationType::Linear),
        (vec![id], InterpolationType::AutoBezier),
        (vec![id], InterpolationType::Hold),
    ] {
        assert!(bag
            .apply_mutation(PropertyMutation::UpdateKeyframesInterpolation {
                path: "position".into(),
                keyframe_ids: ids,
                interpolation: mode,
            })
            .is_err());
        assert_eq!(bag, before, "whole-set refusal must retain every channel");
    }
}

#[test]
fn exact_selected_interpolation_preserves_bits_and_is_order_independent() {
    use mondrian_core::{ExactAutomationCurve, ExactAutomationKeyframe, ParameterId};
    for mode in [
        InterpolationType::Hold,
        InterpolationType::Linear,
        InterpolationType::Bezier,
        InterpolationType::AutoBezier,
        InterpolationType::ContinuousBezier,
    ] {
        let mut source =
            ExactAutomationCurve::new(ParameterId::new_static("test.presets"), 0.0).expect("curve");
        for (time, value) in [(0, -0.0_f64), (1, 0.2), (4, -0.7), (7, 1.1)] {
            source
                .set_keyframe(ExactAutomationKeyframe::linear(
                    TimelineTime::new(time, 7).expect("time"),
                    value,
                ))
                .expect("key");
        }
        let ids = source.keyframes[1..3].iter().map(|key| key.id).collect::<Vec<_>>();
        let mut forward = source.clone();
        forward.set_keyframes_interpolation(&ids, mode).expect("complete preset");
        let mut reverse = source.clone();
        reverse
            .set_keyframes_interpolation(&ids.iter().rev().copied().collect::<Vec<_>>(), mode)
            .expect("reverse preset");
        assert_eq!(forward, reverse, "canonical constraint order");
        forward.validate().expect("constraints");
        for (old, new) in source.keyframes.iter().zip(&forward.keyframes) {
            assert_eq!(new.id, old.id);
            assert_eq!(new.time, old.time);
            assert_eq!(new.value.to_bits(), old.value.to_bits());
        }
        let changed = forward.clone();
        forward.set_keyframes_interpolation(&ids, mode).expect("same preset");
        assert_eq!(forward, changed, "idempotent {mode:?}");
        let reopened: ExactAutomationCurve =
            serde_json::from_slice(&serde_json::to_vec(&forward).expect("encode")).expect("decode");
        assert_eq!(reopened, forward);
        let mut singleton = source.clone();
        let mut one_set = source.clone();
        singleton.set_keyframe_interpolation(ids[0], mode).expect("singleton");
        one_set.set_keyframes_interpolation(&ids[..1], mode).expect("one-element set");
        assert_eq!(singleton, one_set);
    }
}

#[test]
fn exact_selected_interpolation_refuses_invalid_sets_and_unsupported_presets_atomically() {
    use mondrian_core::{ExactAutomationCurve, ExactAutomationKeyframe, ParameterId};
    let mut curve = ExactAutomationCurve::new(ParameterId::new_static("test.refuse.presets"), 0.0)
        .expect("curve");
    for (time, value) in [(0, 0.2), (1, 0.7), (2, 0.4)] {
        curve
            .set_keyframe(ExactAutomationKeyframe::linear(
                TimelineTime::new(time, 1).expect("time"),
                value,
            ))
            .expect("key");
    }
    let ids = curve.keyframes.iter().map(|key| key.id).collect::<Vec<_>>();
    let before = curve.clone();
    for (selection, mode) in [
        (vec![], InterpolationType::AutoBezier),
        (vec![ids[0], ids[0]], InterpolationType::ContinuousBezier),
        (
            vec![ids[0], KeyframeId::new()],
            InterpolationType::AutoBezier,
        ),
        (ids.clone(), InterpolationType::EaseIn),
        (ids.clone(), InterpolationType::EaseOut),
    ] {
        assert!(curve.set_keyframes_interpolation(&selection, mode).is_err());
        assert_eq!(curve, before, "complete refusal");
    }
}

#[test]
fn canonical_paste_preserves_bounded_float_endpoints_and_wide_hold_integers() {
    use mondrian_core::automation::{
        ParameterInvalidValuePolicy, ParameterNumericContract, ParameterUnit,
    };
    let mut bag = PropertyBag::default();
    bag.define(
        PropertyDescriptor::new("gain", "Gain", PropertyValue::Float(0.125)).with_numeric_contract(
            ParameterUnit::Normalized,
            ParameterNumericContract::closed(0.1, 0.2, None, ParameterInvalidValuePolicy::Reject)
                .expect("bounds"),
        ),
    );
    bag.define(PropertyDescriptor::new(
        "counter",
        "Counter",
        PropertyValue::Int(0),
    ));
    for (path, values, mode) in [
        (
            "gain",
            vec![
                AnimationChannelValue::Number(0.1),
                AnimationChannelValue::Number(0.2),
            ],
            InterpolationType::Linear,
        ),
        (
            "counter",
            vec![
                AnimationChannelValue::Integer(i64::MIN + 17),
                AnimationChannelValue::Integer(i64::MAX - 31),
            ],
            InterpolationType::Hold,
        ),
    ] {
        let groups: Vec<_> = values
            .into_iter()
            .enumerate()
            .map(|(index, value)| {
                vec![Keyframe::from_preset(
                    TimelineTime::new(index as i64, 7).expect("time"),
                    value,
                    mode,
                )]
            })
            .collect();
        let ids: Vec<_> = groups.iter().map(|keys| keys[0].id).collect();
        bag.apply_mutation(PropertyMutation::PasteCompleteKeyframes {
            path: path.into(),
            keyframes: groups.clone(),
        })
        .expect("canonical paste");
        let captured = bag
            .property(path)
            .expect("property")
            .capture_complete_keyframes(&ids)
            .expect("canonical capture");
        assert_eq!(
            captured, groups,
            "raw author values and metadata are not native projections"
        );
    }
    let reopened: PropertyBag =
        serde_json::from_slice(&serde_json::to_vec(&bag).expect("serialize"))
            .expect("fresh reopen");
    assert_eq!(reopened, bag);
}

#[test]
fn canonical_paste_retains_independent_metadata_and_replaces_occupied_times() {
    let mut bag = PropertyBag::default();
    bag.define(PropertyDescriptor::new(
        "position",
        "Position",
        PropertyValue::Vec2(Vec2::ZERO),
    ));
    let old = Keyframe::linear(TimelineTime::ZERO, PropertyValue::Vec2(Vec2::ONE));
    bag.apply_mutation(PropertyMutation::SetKeyframe {
        path: "position".into(),
        keyframe: old.clone(),
    })
    .expect("occupied time");
    let x = Keyframe::linear(TimelineTime::ZERO, AnimationChannelValue::Number(0.2));
    let mut y = Keyframe::from_preset(
        TimelineTime::ZERO,
        AnimationChannelValue::Number(0.7),
        InterpolationType::Hold,
    );
    y.id = x.id;
    let expected = vec![x.clone(), y.clone()];
    bag.apply_mutation(
        PropertyMutation::PasteCompleteKeyframes {
            path: "nested.position".into(),
            keyframes: vec![expected.clone()],
        }
        .map_path(|path| path.trim_start_matches("nested.").into()),
    )
    .expect("mapped canonical paste");
    let property = bag.property("position").expect("position");
    assert!(property.capture_complete_keyframes(&[old.id]).is_err());
    assert_eq!(
        property.capture_complete_keyframes(&[x.id]).expect("new identity"),
        vec![expected]
    );
    assert_ne!(x.interp_out, y.interp_out);
    assert!(property.channels().iter().all(|channel| channel.keyframes().len() == 1));
}

#[test]
fn canonical_paste_refuses_whole_invalid_batches_and_reused_identity_moves() {
    let mut bag = PropertyBag::default();
    bag.define(PropertyDescriptor::new(
        "position",
        "Position",
        PropertyValue::Vec2(Vec2::ZERO),
    ));
    let mut groups = Vec::new();
    for index in 0..2 {
        let key = Keyframe::linear(
            TimelineTime::new(index, 1).expect("time"),
            PropertyValue::Vec2(Vec2::ONE),
        );
        let id = key.id;
        bag.apply_mutation(PropertyMutation::SetKeyframe {
            path: "position".into(),
            keyframe: key,
        })
        .expect("seed");
        groups.push(
            bag.property("position")
                .expect("position")
                .capture_complete_keyframes(&[id])
                .expect("capture")
                .remove(0),
        );
    }
    let before = bag.clone();
    let mut moved = groups.clone();
    // Swapping existing IDs across two already-occupied destinations is also a move.
    let first_id = moved[0][0].id;
    let second_id = moved[1][0].id;
    for key in &mut moved[0] {
        key.id = second_id;
    }
    for key in &mut moved[1] {
        key.id = first_id;
    }
    let mut incomplete = groups.clone();
    incomplete[1].pop();
    let mut mismatched = groups.clone();
    mismatched[1][1].id = KeyframeId::new();
    let mut nonfinite = groups.clone();
    nonfinite[1][1].value = AnimationChannelValue::Number(f64::NAN);
    let mut wrong_kind = groups.clone();
    wrong_kind[1][1].value = AnimationChannelValue::Integer(7);
    let duplicate = vec![groups[0].clone(), groups[0].clone()];
    let mut different_times = groups.clone();
    different_times[1][1].time = TimelineTime::new(9, 1).expect("time");
    for invalid in [
        vec![],
        incomplete,
        mismatched,
        nonfinite,
        wrong_kind,
        duplicate,
        different_times,
        moved,
    ] {
        assert!(bag
            .apply_mutation(PropertyMutation::PasteCompleteKeyframes {
                path: "position".into(),
                keyframes: invalid
            })
            .is_err());
        assert_eq!(
            bag, before,
            "valid first groups must not leak into a refused batch"
        );
    }
    let property = bag.property("position").expect("position");
    for invalid in [
        vec![],
        vec![first_id, first_id],
        vec![first_id, KeyframeId::new()],
    ] {
        assert!(property.capture_complete_keyframes(&invalid).is_err());
    }
    let partial = Keyframe::linear(
        TimelineTime::new(3, 1).expect("time"),
        AnimationChannelValue::Number(0.2),
    );
    let partial_id = partial.id;
    bag.apply_mutation(PropertyMutation::SetChannelKeyframe {
        path: "position".into(),
        channel_index: 1,
        keyframe: partial,
    })
    .expect("independent channel key");
    assert!(bag
        .property("position")
        .expect("position")
        .capture_complete_keyframes(&[first_id, partial_id])
        .is_err());
}

#[test]
fn canonical_paste_large_complete_group_keeps_values_and_order_without_per_key_normalization() {
    let mut bag = PropertyBag::default();
    bag.define(PropertyDescriptor::new(
        "gain",
        "Gain",
        PropertyValue::Float(0.0),
    ));
    let groups: Vec<_> = (0..4096)
        .rev()
        .map(|index| {
            vec![Keyframe::linear(
                TimelineTime::new(index, 48000).expect("sample time"),
                AnimationChannelValue::Number(index as f64 / 4097.0),
            )]
        })
        .collect();
    let ids: Vec<_> = groups.iter().map(|keys| keys[0].id).collect();
    bag.apply_mutation(PropertyMutation::PasteCompleteKeyframes {
        path: "gain".into(),
        keyframes: groups.clone(),
    })
    .expect("large complete paste");
    let property = bag.property("gain").expect("gain");
    assert!(property
        .channel(0)
        .expect("channel")
        .keyframes()
        .windows(2)
        .all(|pair| pair[0].time < pair[1].time));
    assert_eq!(
        property.capture_complete_keyframes(&ids).expect("one-pass capture"),
        groups
    );
}

#[test]
fn canonical_paste_refuses_malformed_channel_indices_without_panicking_or_publication() {
    let mut bag = PropertyBag::default();
    bag.define(PropertyDescriptor::new(
        "gain",
        "Gain",
        PropertyValue::Float(0.0),
    ));
    let mut serialized =
        serde_json::to_value(bag.property("gain").expect("gain")).expect("serialize");
    serialized["channels"][0]["index"] = serde_json::json!(usize::MAX);
    let mut malformed: mondrian_core::automation::AnimatedProperty =
        serde_json::from_value(serialized).expect("unadmitted source");
    assert!(malformed.validate().is_err());
    let before = malformed.clone();
    assert!(malformed
        .paste_complete_keyframes(vec![vec![Keyframe::linear(
            TimelineTime::ZERO,
            AnimationChannelValue::Number(0.2)
        )]])
        .is_err());
    assert_eq!(malformed, before);
}

#[test]
fn channel_curve_group_translation_and_removal_preserve_independent_components() {
    use mondrian_core::automation::{ChannelKeyframeEdit, ChannelValueOffset};
    let time = |num, den| TimelineTime::new(num, den).unwrap();
    let mut bag = PropertyBag::default();
    bag.define(PropertyDescriptor::new(
        "position",
        "Position",
        PropertyValue::Vec2(Vec2::ZERO),
    ));
    let group = Keyframe::linear(time(1, 1), PropertyValue::Vec2(Vec2::new(1.0, 2.0)));
    let shared = group.id;
    bag.apply_mutation(PropertyMutation::SetKeyframe { path: "position".into(), keyframe: group })
        .unwrap();
    let x = Keyframe::linear(time(3, 1), AnimationChannelValue::Number(20.0));
    let y = Keyframe::linear(time(3, 1), AnimationChannelValue::Number(90.0));
    let (x_id, y_id) = (x.id, y.id);
    let apply = |bag: &mut PropertyBag, channel_index, edit| {
        bag.apply_mutation(
            PropertyMutation::EditChannelKeyframes {
                path: "nested.position".into(),
                channel_index,
                edit,
            }
            .map_path(|path| path.trim_start_matches("nested.").to_owned()),
        )
    };
    apply(&mut bag, 0, ChannelKeyframeEdit::SetKey { keyframe: x }).unwrap();
    apply(&mut bag, 1, ChannelKeyframeEdit::SetKey { keyframe: y }).unwrap();

    let mut move_x = bag
        .property("position")
        .unwrap()
        .channel(0)
        .unwrap()
        .keyframe_at(time(1, 1))
        .unwrap()
        .clone();
    move_x.time = time(2, 1);
    move_x.value = AnimationChannelValue::Number(6.0);
    apply(
        &mut bag,
        0,
        ChannelKeyframeEdit::SetKey { keyframe: move_x },
    )
    .unwrap();
    assert_eq!(
        bag.property("position").unwrap().keyframe_by_id(shared).unwrap().value,
        PropertyValue::Vec2(Vec2::new(6.0, 2.0))
    );

    apply(
        &mut bag,
        0,
        ChannelKeyframeEdit::Translate {
            keyframe_ids: vec![shared, x_id],
            time_delta: time(1, 2),
            value_offset: Some(ChannelValueOffset { delta: 1.0, steps: 1 }),
        },
    )
    .unwrap();
    let property = bag.property("position").unwrap();
    assert_eq!(property.keyframe_by_id(shared).unwrap().time, time(5, 2));
    assert_eq!(
        property.keyframe_by_id(shared).unwrap().value,
        PropertyValue::Vec2(Vec2::new(7.0, 2.0))
    );
    assert_eq!(
        property.channel(0).unwrap().keyframe_at(time(7, 2)).unwrap().id,
        x_id
    );
    assert_eq!(
        property.channel(1).unwrap().keyframe_at(time(3, 1)).unwrap().id,
        y_id
    );

    let before = bag.clone();
    assert!(
        apply(
            &mut bag,
            0,
            ChannelKeyframeEdit::Translate {
                keyframe_ids: vec![shared],
                time_delta: time(1, 2),
                value_offset: None,
            }
        )
        .is_err(),
        "sibling collision must refuse the whole group"
    );
    assert!(
        apply(
            &mut bag,
            0,
            ChannelKeyframeEdit::Translate {
                keyframe_ids: vec![y_id],
                time_delta: time(1, 2),
                value_offset: None,
            }
        )
        .is_err(),
        "identity must belong to the selected channel"
    );
    assert_eq!(bag, before);
    apply(
        &mut bag,
        0,
        ChannelKeyframeEdit::Interpolation {
            keyframe_ids: vec![shared],
            interpolation: InterpolationType::Hold,
        },
    )
    .unwrap();
    let property = bag.property("position").unwrap();
    assert_eq!(
        property.channel(0).unwrap().keyframe_at(time(5, 2)).unwrap().interp_out,
        mondrian_core::KeyframeInterpolation::Hold
    );
    assert_eq!(
        property.channel(1).unwrap().keyframe_at(time(5, 2)).unwrap().interp_out,
        mondrian_core::KeyframeInterpolation::Linear
    );

    apply(
        &mut bag,
        0,
        ChannelKeyframeEdit::Translate {
            keyframe_ids: vec![x_id],
            time_delta: time(-1, 2),
            value_offset: None,
        },
    )
    .unwrap();
    apply(
        &mut bag,
        0,
        ChannelKeyframeEdit::Remove { keyframe_ids: vec![x_id], retain_time: time(3, 1) },
    )
    .unwrap();
    let property = bag.property("position").unwrap();
    assert!(property.channel(0).unwrap().keyframe_at(time(3, 1)).is_none());
    assert_eq!(
        property.channel(1).unwrap().keyframe_at(time(3, 1)).unwrap().id,
        y_id
    );
    let retained = property.evaluate(time(3, 1));
    apply(
        &mut bag,
        0,
        ChannelKeyframeEdit::Remove {
            keyframe_ids: vec![shared],
            retain_time: time(3, 1),
        },
    )
    .unwrap();
    let property = bag.property("position").unwrap();
    assert!(property.channel(0).unwrap().keyframes().is_empty());
    assert_eq!(property.channel(1).unwrap().keyframes().len(), 1);
    assert_eq!(property.evaluate(time(3, 1)), retained);
    assert!(property.is_animated());
    let reopened: PropertyBag = serde_json::from_slice(&serde_json::to_vec(&bag).unwrap()).unwrap();
    assert_eq!(reopened, bag);
}

#[test]
fn partial_key_group_paste_replaces_only_addressed_channel_time_slots() {
    use mondrian_core::automation::IndexedChannelKeyframe;
    let mut bag = PropertyBag::default();
    bag.define(PropertyDescriptor::new(
        "position",
        "Position",
        PropertyValue::Vec2(Vec2::ZERO),
    ));
    let x = Keyframe::linear(TimelineTime::ZERO, AnimationChannelValue::Number(2.0));
    let y = Keyframe::linear(TimelineTime::ZERO, AnimationChannelValue::Number(8.0));
    let (x_id, y_id) = (x.id, y.id);
    let initial = vec![
        vec![IndexedChannelKeyframe { channel_index: 0, keyframe: x }],
        vec![IndexedChannelKeyframe { channel_index: 1, keyframe: y }],
    ];
    bag.apply_mutation(PropertyMutation::PasteKeyframeGroups {
        path: "position".into(),
        keyframes: initial.clone(),
    })
    .unwrap();
    let property = bag.property("position").unwrap();
    assert_eq!(
        property.capture_keyframe_groups(&[x_id, y_id]).unwrap(),
        initial
    );
    assert!(property.capture_complete_keyframes(&[x_id]).is_err());

    let mut replacement = initial[1].clone();
    replacement[0].keyframe.id = KeyframeId::new();
    replacement[0].keyframe.value = AnimationChannelValue::Number(21.0);
    let before = bag.clone();
    let mut overlapping = replacement.clone();
    overlapping[0].keyframe.id = KeyframeId::new();
    assert!(bag
        .apply_mutation(PropertyMutation::PasteKeyframeGroups {
            path: "position".into(),
            keyframes: vec![replacement.clone(), overlapping],
        })
        .is_err());
    assert_eq!(bag, before, "invalid batch must preserve every channel");
    bag.apply_mutation(PropertyMutation::PasteKeyframeGroups {
        path: "position".into(),
        keyframes: vec![replacement.clone()],
    })
    .unwrap();
    let property = bag.property("position").unwrap();
    assert_eq!(
        property.channel(0).unwrap().keyframe_at(TimelineTime::ZERO).unwrap().id,
        x_id
    );
    assert_eq!(
        property.channel(1).unwrap().keyframe_at(TimelineTime::ZERO).unwrap().id,
        replacement[0].keyframe.id
    );
    assert_eq!(
        property.evaluate(TimelineTime::ZERO),
        PropertyValue::Vec2(Vec2::new(2.0, 21.0))
    );
}
