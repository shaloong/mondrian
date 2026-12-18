use super::*;
use mondrian_core::{
    effect_data::{EffectNode, EffectType},
    AssetId, Color, Rational, TimelineTime,
};

fn clip(frame: i64) -> Clip {
    let mut clip = Clip::new_solid_color(
        AssetId::new(),
        Color::BLACK,
        TimelineTime::new(frame, 24).unwrap(),
        TimelineTime::new(8, 24).unwrap(),
    )
    .unwrap();
    clip.add_effect_node(EffectNode::new(EffectType::External(
        "fixture.named".into(),
    )));
    clip
}

fn input(port: &str, source: EffectImageInputSource) -> EffectImageInput {
    EffectImageInput { port: port.into(), source }
}

fn sequence(clips: Vec<Clip>) -> Sequence {
    let mut sequence = Sequence::new("image connections");
    sequence.settings.frame_rate = Rational::new(24, 1);
    sequence.video_tracks.clear();
    let mut track = crate::Track::new_video("sources");
    track.clips = clips.into();
    sequence.video_tracks.push(track);
    sequence
}

#[test]
fn absence_and_authored_zero_connections_have_distinct_wire_values() {
    let mut clip = clip(0);
    let effect = clip.effects[0].id;
    let legacy = serde_json::to_value(&clip).unwrap();
    assert!(legacy.get("effect_image_inputs").is_none());
    assert!(clip.image_inputs_for_effect(effect).is_none());
    clip.set_effect_image_inputs(effect, Some(vec![])).unwrap();
    assert_eq!(clip.image_inputs_for_effect(effect), Some([].as_slice()));
    let wire = serde_json::to_value(&clip).unwrap();
    assert_eq!(
        wire["effect_image_inputs"][0]["inputs"],
        serde_json::json!([])
    );
    let decoded: Clip = serde_json::from_value(wire).unwrap();
    assert_eq!(decoded, clip);
    clip.set_effect_image_inputs(effect, None).unwrap();
    assert_eq!(serde_json::to_value(&clip).unwrap(), legacy);
}

#[test]
fn invalid_port_edits_are_atomic_and_never_use_display_indexes() {
    let mut clip = clip(0);
    let effect = clip.effects[0].id;
    let upstream = EffectImageInputSource::Upstream;
    clip.set_effect_image_inputs(effect, Some(vec![input("Exact port", upstream)]))
        .unwrap();
    let before = clip.clone();
    for ports in [
        vec![input("", upstream)],
        vec![input("bad\0port", upstream)],
        vec![input("duplicate", upstream), input("duplicate", upstream)],
    ] {
        assert!(clip.set_effect_image_inputs(effect, Some(ports)).is_err());
        assert_eq!(clip, before);
    }
    assert!(matches!(
        clip.set_effect_image_inputs(EffectId::new(), Some(vec![])),
        Err(EffectImageInputError::MissingEffect { .. })
    ));
    assert_eq!(clip, before);
}

#[test]
fn source_references_and_cycles_are_checked_even_for_disabled_effects() {
    let mut a = clip(0);
    let b = clip(8);
    let c = clip(16);
    let (a_id, b_id, c_id) = (a.id, b.id, c.id);
    let a_effect = a.effects[0].id;
    a.set_effect_image_inputs(
        a_effect,
        Some(vec![
            input("first", EffectImageInputSource::ClipImage { clip_id: b_id }),
            input(
                "fanout",
                EffectImageInputSource::ClipImage { clip_id: b_id },
            ),
            input("prefix", EffectImageInputSource::Upstream),
        ]),
    )
    .unwrap();
    let mut seq = sequence(vec![a, b, c]);
    seq.validate_author_identities().unwrap();
    let b = &mut seq.video_tracks[0].clips[1];
    b.set_effect_image_inputs(
        b.effects[0].id,
        Some(vec![input(
            "source",
            EffectImageInputSource::ClipImage { clip_id: c_id },
        )]),
    )
    .unwrap();
    seq.validate_author_identities().unwrap();
    let c = &mut seq.video_tracks[0].clips[2];
    c.set_effect_image_inputs(
        c.effects[0].id,
        Some(vec![input(
            "cycle",
            EffectImageInputSource::ClipImage { clip_id: a_id },
        )]),
    )
    .unwrap();
    c.effects[0].is_enabled = false;
    c.is_disabled = true;
    assert!(matches!(
        seq.validate_effect_image_inputs(),
        Err(EffectImageInputError::Cycle { .. })
    ));
    assert!(seq.validate_author_identities().is_err());
    let c = &mut seq.video_tracks[0].clips[2];
    c.set_effect_image_inputs(
        c.effects[0].id,
        Some(vec![input(
            "missing",
            EffectImageInputSource::ClipImage { clip_id: ClipId::new() },
        )]),
    )
    .unwrap();
    assert!(matches!(
        seq.validate_effect_image_inputs(),
        Err(EffectImageInputError::MissingSource { .. })
    ));
}

#[test]
fn source_targets_need_real_picture_owners_and_unique_effect_rows() {
    let mut owner = clip(0);
    let source = Clip::new_adjustment_layer(
        AssetId::new(),
        TimelineTime::ZERO,
        TimelineTime::new(1, 1).unwrap(),
    )
    .unwrap();
    owner
        .set_effect_image_inputs(
            owner.effects[0].id,
            Some(vec![input(
                "source",
                EffectImageInputSource::ClipImage { clip_id: source.id },
            )]),
        )
        .unwrap();
    let mut seq = sequence(vec![owner, source]);
    assert!(matches!(
        seq.validate_effect_image_inputs(),
        Err(EffectImageInputError::NonPictureSource { .. })
    ));
    let owner = &mut seq.video_tracks[0].clips[0];
    owner.set_effect_image_inputs(owner.effects[0].id, Some(vec![])).unwrap();
    let duplicate = owner.effect_image_inputs[0].clone();
    owner.effect_image_inputs.push(duplicate);
    assert!(matches!(
        seq.validate_effect_image_inputs(),
        Err(EffectImageInputError::DuplicateEffect { .. })
    ));
    seq.video_tracks[0].clips[0].effect_image_inputs.pop();
    seq.video_tracks[0].clips[0].effect_image_inputs[0].effect_id = EffectId::new();
    assert!(matches!(
        seq.validate_effect_image_inputs(),
        Err(EffectImageInputError::MissingEffect { .. })
    ));
}

#[test]
fn sequence_and_clip_forks_remap_only_their_owned_identity_sets() {
    let source = clip(8);
    let mut owner = clip(0);
    owner
        .set_effect_image_inputs(
            owner.effects[0].id,
            Some(vec![input(
                "source",
                EffectImageInputSource::ClipImage { clip_id: source.id },
            )]),
        )
        .unwrap();
    let old_source = source.id;
    let old_effect = owner.effects[0].id;
    let mut single = owner.clone();
    single.fork_visual_placement_identities();
    assert_ne!(single.effects[0].id, old_effect);
    assert_eq!(
        single.effect_image_inputs[0].effect_id,
        single.effects[0].id
    );
    assert_eq!(
        single.effect_image_inputs[0].inputs[0].source,
        EffectImageInputSource::ClipImage { clip_id: old_source }
    );
    let original = sequence(vec![owner, source]);
    let before = serde_json::to_value(&original).unwrap();
    let mut forked = original.clone();
    forked.fork_author_identities_for_sequence_duplicate();
    forked.validate_author_identities().unwrap();
    let clips = &forked.video_tracks[0].clips;
    assert_eq!(
        clips[0].effect_image_inputs[0].effect_id,
        clips[0].effects[0].id
    );
    assert_eq!(
        clips[0].effect_image_inputs[0].inputs[0].source,
        EffectImageInputSource::ClipImage { clip_id: clips[1].id }
    );
    assert_ne!(clips[1].id, old_source);
    assert_eq!(serde_json::to_value(&original).unwrap(), before);
}

#[test]
fn effect_reorder_preserves_edges_and_removal_retires_them() {
    let mut clip = clip(0);
    let first = clip.effects[0].id;
    let second = clip.add_effect_node(EffectNode::new(EffectType::External("other".into())));
    clip.set_effect_image_inputs(
        first,
        Some(vec![input("input", EffectImageInputSource::Upstream)]),
    )
    .unwrap();
    clip.reorder_effect_relative(first, crate::clip::EffectRelativePlacement::After(second))
        .unwrap();
    assert!(clip.image_inputs_for_effect(first).is_some());
    clip.remove_effect(first).unwrap();
    assert!(clip.effect_image_inputs.is_empty());
    assert_eq!(clip.effects[0].id, second);
}

#[test]
fn source_layout_bound_is_checked_before_port_traversal() {
    let mut clip = clip(0);
    let effect = clip.effects[0].id;
    let too_many =
        vec![input("input", EffectImageInputSource::Upstream); MAX_EFFECT_IMAGE_INPUTS + 1];
    assert!(matches!(
        clip.set_effect_image_inputs(effect, Some(too_many)),
        Err(EffectImageInputError::TooManyInputs { .. })
    ));
    assert!(clip.effect_image_inputs.is_empty());
}

#[test]
fn long_source_chains_use_bounded_iterative_traversal() {
    let mut clips = (0..1024).map(|i| clip(i * 8)).collect::<Vec<_>>();
    for index in 1..clips.len() {
        let source = clips[index - 1].id;
        let effect = clips[index].effects[0].id;
        clips[index]
            .set_effect_image_inputs(
                effect,
                Some(vec![input(
                    "image",
                    EffectImageInputSource::ClipImage { clip_id: source },
                )]),
            )
            .unwrap();
    }
    let mut seq = sequence(clips);
    seq.validate_effect_image_inputs().unwrap();
    let last = seq.video_tracks[0].clips.last().unwrap().id;
    let first = &mut seq.video_tracks[0].clips[0];
    first
        .set_effect_image_inputs(
            first.effects[0].id,
            Some(vec![input(
                "cycle",
                EffectImageInputSource::ClipImage { clip_id: last },
            )]),
        )
        .unwrap();
    assert!(matches!(
        seq.validate_effect_image_inputs(),
        Err(EffectImageInputError::Cycle { .. })
    ));
}

#[test]
fn port_storage_is_charged_and_shared_snapshots_do_not_charge_it_twice() {
    let mut clip = clip(0);
    let mut collector = AuthoringFootprintCollector::new();
    collector.collect(&clip).unwrap();
    let before = collector.finish().total_bytes();
    let port = "p".repeat(4096);
    clip.set_effect_image_inputs(
        clip.effects[0].id,
        Some(vec![input(&port, EffectImageInputSource::Upstream)]),
    )
    .unwrap();
    let mut collector = AuthoringFootprintCollector::new();
    collector.collect(&clip).unwrap();
    let one = collector.finish().total_bytes();
    assert!(one >= before + port.len() as u64);
    let mut collector = AuthoringFootprintCollector::new();
    collector.collect(&clip.effect_image_inputs).unwrap();
    let connections = collector.finish().total_bytes();
    let snapshot = clip.clone();
    let mut collector = AuthoringFootprintCollector::new();
    // Clip labels legitimately clone their own storage. Only the shared image
    // connection allocation and its ports must be charged once here.
    collector.collect(&clip.effect_image_inputs).unwrap();
    collector.collect(&snapshot.effect_image_inputs).unwrap();
    assert_eq!(collector.finish().total_bytes(), connections);
}
