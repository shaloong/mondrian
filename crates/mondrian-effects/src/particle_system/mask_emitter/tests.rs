use super::*;
use crate::{
    apply_compiled_effect_graph_rgba_f32, instantiate_effect_node,
    lower_effect_graph_to_gpu_pipeline, EffectColorDomain, EffectFloatFrameView, EffectFrameExtent,
    EffectNode, EffectType, EffectValueFormat, EffectWorkingPrecision, MaskEvaluation,
    PreparedEffectProgram,
};
use mondrian_core::{
    mask_data::{BezierPoint, MaskParticipation, MaskShapeInterpolation},
    ColorFrameAlpha, ImageSampling, MaskId, PropertyValue, WorkingColorSpace,
};

fn region(x: f32) -> MaskShape {
    MaskShape::Rectangle {
        x,
        y: 0.2,
        width: 0.2,
        height: 0.6,
        corner_radius: 0.,
    }
}

fn mask(shape: MaskShape) -> MaskComponent {
    let mut m = MaskComponent::new(
        "Emitter".into(),
        MaskEvaluation { shape, ..Default::default() },
    );
    m.participation = MaskParticipation::EffectOnly;
    m
}

fn node(id: Option<MaskId>) -> EffectNode {
    let mut node = instantiate_effect_node(EffectType::ParticleSystem).unwrap();
    for (key, value) in [
        ("emitter_shape", PropertyValue::Enum("mask".into())),
        ("emitter_mask", PropertyValue::MaskReference(id)),
        ("speed", PropertyValue::Float(0.)),
        ("rate", PropertyValue::Float(120.)),
        ("size", PropertyValue::Float(3.)),
    ] {
        node.set_static_value_by_parameter(&node.effect_type.parameter_id(key).unwrap(), value)
            .unwrap();
    }
    node
}

#[test]
fn particle_mask_births_freeze_held_geometry_and_replay_after_seeking() {
    let mut track = mask(region(0.1));
    let half = TimelineTime::new(1, 2).unwrap();
    track.set_shape_animation_enabled(true, TimelineTime::ZERO).unwrap();
    track.write_shape(half, region(0.7), MaskShapeInterpolation::Hold).unwrap();
    let effect = node(Some(track.id));
    let reopened = serde_json::from_slice(&serde_json::to_vec(&effect).unwrap()).unwrap();
    let program =
        PreparedEffectProgram::prepare(&[reopened], &[track], WorkingColorSpace::LinearRec709)
            .unwrap();
    let graph = program.evaluate(TimelineTime::ONE).unwrap();
    assert!(graph.auxiliary_inputs().is_empty());
    assert!(lower_effect_graph_to_gpu_pipeline(&graph).unwrap().requires_image_sampling());
    let extent = EffectFrameExtent::new(128, 64);
    let input = vec![[0.; 4]; 128 * 64];
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    let render = |time| {
        apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(extent, format, ImageSampling::UNIT_SQUARE, &input),
            &program.evaluate(time).unwrap(),
            0,
        )
        .unwrap()
    };
    let full = render(TimelineTime::ONE);
    let early = render(half);
    let covered = |pixels: &[[f32; 4]], lo: usize, hi: usize| {
        pixels.chunks_exact(128).any(|line| line[lo..hi].iter().any(|p| p[3] > 0.5))
    };
    assert!(covered(early.pixels(), 0, 48));
    assert!(!covered(early.pixels(), 80, 128));
    assert!(covered(full.pixels(), 0, 48));
    assert!(covered(full.pixels(), 80, 128));
    assert!(!covered(full.pixels(), 48, 80));
    for (before, after) in early.pixels().chunks_exact(128).zip(full.pixels().chunks_exact(128)) {
        assert_eq!(before[..48], after[..48]);
    }
    assert_eq!(render(TimelineTime::ONE).pixels(), full.pixels());
}

#[test]
fn particle_mask_respects_linear_keys_and_rejects_ambiguous_disabled_or_open_sources() {
    let mut track = mask(region(0.1));
    let id = track.id;
    track.set_shape_animation_enabled(true, TimelineTime::ZERO).unwrap();
    track
        .write_shape(
            TimelineTime::ZERO,
            region(0.1),
            MaskShapeInterpolation::Linear,
        )
        .unwrap();
    track
        .write_shape(TimelineTime::ONE, region(0.7), MaskShapeInterpolation::Hold)
        .unwrap();
    let half = TimelineTime::new(1, 2).unwrap();
    let mut sampler = MaskEmitter::new(&track).unwrap();
    let midpoint = sampler.sample(half, [0.5, 0.5]).unwrap().unwrap();
    assert!((midpoint[0] - 0.5).abs() < 1e-6);
    assert!(sampler.sample(TimelineTime::ONE, [0.5, 0.5]).unwrap().unwrap()[0] > 0.79);
    let prepare = |id, tracks: &[MaskComponent]| {
        PreparedEffectProgram::prepare(&[node(id)], tracks, WorkingColorSpace::LinearRec709)
    };
    assert!(prepare(None, &[]).unwrap().evaluate(half).unwrap().graph().is_identity());
    assert!(prepare(Some(id), &[]).is_err());
    assert!(prepare(Some(id), &[track.clone(), track.clone()]).is_err());
    track.enabled = false;
    assert!(prepare(Some(id), &[track]).is_err());
    let open = mask(MaskShape::Path { points: vec![], closed: false });
    assert!(prepare(Some(open.id), &[open]).is_err());
    let empty = mask(MaskShape::Ellipse {
        center: glam::Vec2::splat(0.5),
        radii: glam::Vec2::ZERO,
    });
    assert!(prepare(Some(empty.id), &[empty])
        .unwrap()
        .evaluate(half)
        .unwrap()
        .graph()
        .is_identity());
}

fn polygon(vertices: &[[f32; 2]]) -> MaskShape {
    MaskShape::Path {
        closed: true,
        points: vertices.iter().map(|&p| BezierPoint::new(glam::Vec2::from_array(p))).collect(),
    }
}

#[test]
fn particle_mask_samples_concave_and_self_intersecting_paths_by_area() {
    let concave = polygon(&[
        [0., 0.],
        [1., 0.],
        [1., 0.25],
        [0.25, 0.25],
        [0.25, 1.],
        [0., 1.],
    ]);
    let crossed = polygon(&[[0., 0.], [1., 1.], [0., 1.], [1., 0.]]);
    let mut budget = MAX_VISITS;
    let a = Region::new(&concave, &mut budget).unwrap();
    let b = Region::new(&crossed, &mut budget).unwrap();
    let mut upper = 0;
    for i in 0..700 {
        let uv = [(i as f64 + 0.5) / 700., f64::from((i * 311) % 700) / 700.];
        let p = a.sample(uv).unwrap();
        assert!(p.x <= 0.25 || p.y <= 0.25);
        upper += usize::from(p.y < 0.25);
        let p = b.sample(uv).unwrap();
        assert!((p.x - 0.5).abs() <= (p.y - 0.5).abs() + 1e-12);
    }
    assert_eq!(upper, 400);
    let mut exhausted = 0;
    assert!(matches!(
        Region::new(&concave, &mut exhausted),
        Err(ParticleError::MaskBudget)
    ));
}
