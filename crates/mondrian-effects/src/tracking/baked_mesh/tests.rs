use super::*;
use serde_json::json;
use TimelineTime as T;

fn planar() -> EffectNode {
    EffectNode::new(EffectType::PlanarTracker)
}

fn identity() -> Grid {
    std::array::from_fn(|i| [(i % 3) as f32 * 0.5, (i / 3) as f32 * 0.5])
}

fn shift(x: f32) -> Grid {
    identity().map(|[u, v]| [u + x, v])
}

fn sample() -> BakedMesh {
    BakedMesh::new(vec![
        (T::NEGATIVE_ONE_THIRD, shift(-0.25)),
        (T::ONE, shift(0.75)),
    ])
    .unwrap()
}

#[test]
fn baked_mesh_holds_both_endpoints_and_respects_rational_time() {
    let curve = sample();
    for (time, expected) in [
        (T::NEGATIVE_ONE, shift(-0.25)),
        (T::NEGATIVE_ONE_THIRD, shift(-0.25)),
        (T::ZERO, identity()),
        (T::ONE_THIRD, shift(0.25)),
        (T::ONE, shift(0.75)),
        (T::new(31, 30).unwrap(), shift(0.75)),
    ] {
        let value = curve.grade_at(time).unwrap();
        assert_eq!(value, grade(expected).unwrap());
        assert_eq!(value.source(), None);
    }
}

#[test]
fn baked_mesh_interpolates_adjacent_ticks_without_rounding_absolute_time() {
    let tick = |delta| T::new(i64::MAX - delta, 1).unwrap();
    assert_eq!(tick(2).to_f64(), tick(0).to_f64());
    let curve = BakedMesh::new(vec![(tick(2), shift(-1.)), (tick(0), shift(1.))]).unwrap();
    assert!(curve.grade_at(tick(1)).unwrap().is_identity());
    let min = T::new(i64::MIN, i64::MAX).unwrap();
    let max = T::new(i64::MAX, i64::MAX - 1).unwrap();
    let span = BakedMesh::new(vec![(min, shift(-1.)), (max, shift(1.))]).unwrap();
    assert!(span.grade_at(T::ZERO).unwrap().is_identity());
}

#[test]
fn baked_mesh_preserves_reflections_while_rejecting_folds_in_space_or_time() {
    let mirror = identity().map(|[x, y]| [1. - x, y]);
    let reflected = BakedMesh::new(vec![
        (T::ZERO, mirror),
        (T::ONE, mirror.map(|[x, y]| [x, y + 2.])),
    ])
    .unwrap();
    assert_eq!(
        reflected.grade_at(T::new(1, 2).unwrap()).unwrap().gpu_points(),
        &mirror.map(|[x, y]| [x, y + 1.])
    );
    assert!(BakedMesh::new(vec![(T::ZERO, identity()), (T::ONE, mirror)]).is_err());
    let mut folded = identity();
    folded[4] = [1.2, 0.7];
    for bad in [
        folded,
        shift(f32::INFINITY),
        shift(f32::NAN),
        shift(10_001.),
    ] {
        assert!(BakedMesh::new(vec![(T::ZERO, bad)]).is_err());
    }
    // Positive determinants at both keys and at the midpoint, but a
    // singular similarity at t = 1/7. The adjacent f32 tick is unsafe too.
    let half_turn = identity().map(|[x, y]| [-6. * x, -6. * y]);
    let midpoint = identity().map(|[x, y]| [-2.5 * x, -2.5 * y]);
    for key in [half_turn, midpoint] {
        assert!(BakedMesh::new(vec![(T::ZERO, key)]).is_ok());
    }
    assert_eq!(
        BakedMesh::new(vec![(T::ZERO, identity()), (T::ONE, half_turn)]),
        Err(TrackingError::DegenerateTransform)
    );
    // Two different singular times leave a short inverted interval.
    let inverted = identity().map(|[x, y]| [-6. * x, -6.1 * y]);
    assert!(BakedMesh::new(vec![(T::ZERO, identity()), (T::ONE, inverted)]).is_err());
}

#[test]
fn baked_mesh_accepts_safe_turns_and_large_changes_of_scale() {
    let turn = identity().map(|[x, y]| [-y, x]);
    let expand = turn.map(|[x, y]| [1000. * x, 1000. * y]);
    let curve = BakedMesh::new(vec![
        (T::ZERO, identity()),
        (T::ONE, turn),
        (T::new(2, 1).unwrap(), expand),
    ])
    .unwrap();
    for t in 0..=128 {
        assert!(curve.grade_at(T::new(t, 64).unwrap()).is_ok());
    }
}

#[test]
fn baked_mesh_metadata_roundtrips_only_on_independent_planar_nodes() {
    let mut effect = planar();
    effect.params = Value::Null;
    assert!(!BakedMesh::is_baked(&effect));
    assert_eq!(BakedMesh::from_effect(&effect).unwrap(), None);
    let baked = sample();
    baked.store_in_effect(&mut effect).unwrap();
    assert!(BakedMesh::is_baked(&effect));
    effect.params["other"] = json!({"untouched": true});
    baked.store_in_effect(&mut effect).unwrap();
    assert_eq!(effect.params["other"]["untouched"], true);
    let wire = serde_json::to_string(&effect).unwrap();
    let restored = serde_json::from_str(&wire).unwrap();
    assert_eq!(
        BakedMesh::from_effect(&restored).unwrap(),
        Some(baked.clone())
    );
    let mut wrong = EffectNode::new(EffectType::PointTracker);
    wrong.params = effect.params.clone();
    assert!(!BakedMesh::is_baked(&wrong));
    assert!(BakedMesh::from_effect(&wrong).is_err());
    for mut node in [effect, wrong] {
        node.params[MotionAnalysis::KEY] = Value::Null;
        let before = node.params.clone();
        assert!(BakedMesh::from_effect(&node).is_err());
        assert!(baked.store_in_effect(&mut node).is_err());
        assert_eq!(node.params, before);
    }
}

#[test]
fn baked_mesh_rejects_unknown_revisions_invalid_rows_and_noncanonical_times() {
    let mut node = planar();
    let baked = sample();
    baked.store_in_effect(&mut node).unwrap();
    let wire = node.params[BakedMesh::KEY].clone();
    let mut invalid = vec![
        Value::Null,
        json!([]),
        json!({}),
        json!({"revision":1,"samples":[]}),
    ];
    for (pointer, value) in [
        ("/revision", json!(2)),
        ("/samples/0/0", json!([-2, 6])),
        ("/samples/0/0", json!([1, -3])),
        ("/samples/0/0", json!([1, 0])),
        ("/samples/0/0", json!([1, 1])),
        ("/samples/0/0", json!([2, 1])),
        ("/samples/0/0", json!([1.5, 4])),
        ("/samples/0/1", json!([[0, 0]])),
        ("/samples/0/1/3", json!([0, 0, 0])),
        ("/samples/0/1/0/0", json!(1e60)),
        ("/samples/0/1/4", json!([-20, -20])),
        (
            "/samples/0/1",
            json!(identity().map(|[x, y]| [-6. * x, -6. * y])),
        ),
    ] {
        let mut value_copy = wire.clone();
        *value_copy.pointer_mut(pointer).unwrap() = value;
        invalid.push(value_copy);
    }
    let mut extra = wire;
    extra["extension"] = json!(true);
    invalid.push(extra);
    for damaged in invalid {
        node.params[BakedMesh::KEY] = damaged;
        assert!(BakedMesh::is_baked(&node));
        assert!(BakedMesh::from_effect(&node).is_err(), "{:?}", node.params);
    }
    node.params = json!([]);
    assert!(BakedMesh::from_effect(&node).is_err());
    assert!(baked.store_in_effect(&mut node).is_err());
    assert_eq!(node.params, json!([]));
}

#[test]
fn baked_mesh_capacity_and_retained_bytes_are_exact() {
    assert!(BakedMesh::new(Vec::new()).is_err());
    let mut keys = (0..=BakedMesh::MAX_SAMPLES)
        .map(|i| (T::new(i as i64, 24).unwrap(), identity()))
        .collect::<Vec<_>>();
    assert!(BakedMesh::new(keys.clone()).is_err());
    keys.pop();
    let mesh = BakedMesh::new(keys).unwrap();
    assert_eq!(
        mesh.retained_bytes_estimate(),
        size_of::<BakedMesh>() + size_of::<Sample>() * BakedMesh::MAX_SAMPLES
    );
    let mut node = planar();
    node.params[BakedMesh::KEY] =
        json!({"revision":1,"samples":vec![Value::Null;BakedMesh::MAX_SAMPLES+1]});
    assert!(BakedMesh::from_effect(&node).is_err());
}
