use super::*;
use crate::app::product_action::{
    ProductAction, VisualEffectProductAction, VisualEffectSetImageInputsPayload,
};
use mondrian_core::{
    effect_data::{EffectNode, EffectType},
    AssetId, Color, Rational, TimelineTime,
};
use mondrian_timeline::{EffectImageInput, EffectImageInputSource};

fn fixture() -> (tempfile::TempDir, AppState, ClipId, ClipId) {
    let directory = tempfile::tempdir().unwrap();
    let mut state = AppState::new();
    state
        .create_new_project_at(
            directory.path().join("sources.mdp"),
            "Image wiring",
            SequenceSettings::MIN_WIDTH,
            SequenceSettings::MIN_HEIGHT,
            Rational::new(24, 1),
        )
        .unwrap();
    let (source, owner) = state
        .commit_active_sequence_edit("fixture", |sequence| {
            let source = Clip::new_solid_color(
                AssetId::new(),
                Color::BLACK,
                TimelineTime::ZERO,
                TimelineTime::new(4, 24)?,
            )?;
            let mut owner = Clip::new_solid_color(
                AssetId::new(),
                Color::BLACK,
                TimelineTime::new(4, 24)?,
                TimelineTime::new(4, 24)?,
            )?;
            let effect = owner.add_effect_node(EffectNode::new(EffectType::External(
                "fixture.named".into(),
            )));
            owner.set_effect_image_inputs(
                effect,
                Some(vec![EffectImageInput {
                    port: "Source".into(),
                    source: EffectImageInputSource::ClipImage { clip_id: source.id },
                }]),
            )?;
            let ids = (source.id, owner.id);
            sequence.video_tracks[0].add_clip(source)?;
            sequence.video_tracks[0].add_clip(owner)?;
            Ok(ids)
        })
        .unwrap();
    (directory, state, source, owner)
}

#[test]
fn public_image_connection_edit_keeps_one_transaction_and_refuses_invalid_owners() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let (_directory, mut state, _source, owner) = fixture();
    let initial = state.active_sequence().unwrap().find_clip(owner).unwrap().clone();
    let effect = initial.effects[0].id;
    let write = |effect_id, inputs| {
        ProductAction::VisualEffect(VisualEffectProductAction::SetImageInputs(
            VisualEffectSetImageInputsPayload { clip_id: owner, effect_id, inputs },
        ))
    };
    let empty = write(effect, Some(Vec::new()));
    assert!(state.product_action_availability().allows(&empty));
    state.dispatch_action(empty.clone().into_external_action()).unwrap();
    let valid = serde_json::to_value(state.active_sequence().unwrap().find_clip(owner)).unwrap();
    let revision = state.active_sequence().unwrap().revision;
    assert!(!state.product_action_availability().allows(&empty));
    assert!(matches!(
        state.dispatch_action(empty.into_external_action()),
        Err(mondrian_core::MondrianError::ActionNotExecuted { .. })
    ));
    assert_eq!(state.active_sequence().unwrap().revision, revision);
    let missing = write(EffectId::new(), None);
    assert!(!state.product_action_availability().allows(&missing));
    assert!(state.dispatch_action(missing.into_external_action()).is_err());
    for clip_id in [owner, ClipId::new()] {
        assert!(
            state
                .dispatch_action(
                    write(
                        effect,
                        Some(vec![EffectImageInput {
                            port: "Source".into(),
                            source: EffectImageInputSource::ClipImage { clip_id },
                        }]),
                    )
                    .into_external_action(),
                )
                .is_err(),
            "cycle or dangling reference must roll back"
        );
        assert_eq!(
            serde_json::to_value(state.active_sequence().unwrap().find_clip(owner)).unwrap(),
            valid
        );
    }
    assert!(state.undo_timeline().unwrap());
    assert_eq!(
        state.active_sequence().unwrap().find_clip(owner).unwrap().effect_image_inputs,
        initial.effect_image_inputs
    );
    assert!(state.redo_timeline().unwrap());
    assert_eq!(
        serde_json::to_value(state.active_sequence().unwrap().find_clip(owner)).unwrap(),
        valid
    );
    let clear = write(effect, None);
    state.dispatch_action(clear.clone().into_external_action()).unwrap();
    assert_eq!(
        state
            .active_sequence()
            .unwrap()
            .find_clip(owner)
            .unwrap()
            .image_inputs_for_effect(effect),
        None
    );
    assert!(state.undo_timeline().unwrap());
    state.active_sequence_mut_uncommitted().unwrap().video_tracks[0].is_locked = true;
    assert!(!state.product_action_availability().allows(&clear));
    assert!(matches!(
        state.dispatch_action(clear.into_external_action()),
        Err(mondrian_core::MondrianError::TrackLocked { .. })
    ));
    assert_eq!(
        serde_json::to_value(state.active_sequence().unwrap().find_clip(owner)).unwrap(),
        valid
    );
}

#[test]
fn pasted_sibling_sources_remap_together_and_history_keeps_the_same_graph() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let (_directory, mut state, source, owner) = fixture();
    state.select_all_clips();
    assert!(state.copy_selected_clips_to_clipboard().unwrap());
    let before = state.active_sequence().unwrap().clone();
    assert_eq!(state.paste_clip_clipboard_at_frame(12).unwrap(), 2);
    let pasted = state.active_sequence().unwrap().clone();
    let new = state
        .selected_clips()
        .iter()
        .map(|selection| selection.clip_id)
        .collect::<Vec<_>>();
    let new_owner = *new
        .iter()
        .find(|&&id| !pasted.find_clip(id).unwrap().effect_image_inputs.is_empty())
        .unwrap();
    let new_source = *new.iter().find(|&&id| id != new_owner).unwrap();
    let clip = pasted.find_clip(new_owner).unwrap();
    assert_eq!(clip.effect_image_inputs[0].effect_id, clip.effects[0].id);
    assert_eq!(
        clip.effect_image_inputs[0].inputs[0].source,
        EffectImageInputSource::ClipImage { clip_id: new_source }
    );
    assert_eq!(
        pasted.find_clip(owner).unwrap().effect_image_inputs[0].inputs[0].source,
        EffectImageInputSource::ClipImage { clip_id: source }
    );
    pasted.validate_author_identities().unwrap();
    assert!(state.undo_timeline().unwrap());
    assert_eq!(
        state.active_sequence().unwrap().video_tracks,
        before.video_tracks
    );
    assert!(state.redo_timeline().unwrap());
    assert_eq!(
        state.active_sequence().unwrap().video_tracks,
        pasted.video_tracks
    );
    state.close_project().unwrap();
}

#[test]
fn copying_only_the_owner_keeps_its_uncopied_source_reference() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let (_directory, mut state, source, owner) = fixture();
    state.select_clip_by_id(owner).unwrap();
    assert!(state.copy_selected_clips_to_clipboard().unwrap());
    assert_eq!(state.paste_clip_clipboard_at_frame(12).unwrap(), 1);
    let pasted = state.selected_clips()[0].clip_id;
    assert_ne!(pasted, owner);
    let clip = state.active_sequence().unwrap().find_clip(pasted).unwrap();
    assert_eq!(
        clip.effect_image_inputs[0].inputs[0].source,
        EffectImageInputSource::ClipImage { clip_id: source }
    );
    state.active_sequence().unwrap().validate_author_identities().unwrap();
    state.close_project().unwrap();
}

#[test]
fn deleting_a_referenced_source_refuses_the_whole_author_transaction() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let (_directory, mut state, source, _owner) = fixture();
    let before = state.active_sequence().unwrap().clone();
    let result = state.commit_active_sequence_edit("remove referenced image", |sequence| {
        sequence.video_tracks[0].clips.retain(|clip| clip.id != source);
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(state.active_sequence().unwrap(), &before);
    state.close_project().unwrap();
}
