use super::*;
use mondrian_core::{
    effect_data::{EffectNode, EffectType},
    Color, Rational, TimelineTime,
};
use mondrian_timeline::{Clip, EffectImageInput, EffectImageInputSource, Track};

fn document_with_connections() -> ProjectDocument {
    let mut document = test_document();
    let sequence = document.sequences.active_mut().unwrap();
    sequence.settings.frame_rate = Rational::new(24, 1);
    sequence.video_tracks.clear();
    let source = Clip::new_solid_color(
        AssetId::new(),
        Color::BLACK,
        TimelineTime::ZERO,
        TimelineTime::new(8, 24).unwrap(),
    )
    .unwrap();
    let mut owner = Clip::new_solid_color(
        AssetId::new(),
        Color::BLACK,
        TimelineTime::new(8, 24).unwrap(),
        TimelineTime::new(8, 24).unwrap(),
    )
    .unwrap();
    let effect = owner.add_effect_node(EffectNode::new(EffectType::External(
        "fixture.named".into(),
    )));
    owner
        .set_effect_image_inputs(
            effect,
            Some(vec![EffectImageInput {
                port: "Exact native port".into(),
                source: EffectImageInputSource::ClipImage { clip_id: source.id },
            }]),
        )
        .unwrap();
    let mut track = Track::new_video("sources");
    track.clips = vec![source, owner].into();
    sequence.video_tracks.push(track);
    document
}

#[test]
fn archive_retains_connections_and_a_schema35_reader_refuses_them() {
    let document = document_with_connections();
    document.validate().unwrap();
    let root = unique_temp_dir("image-inputs");
    let database = root.join("index.db");
    fs::write(&database, b"library fixture").unwrap();
    let archive = root.join("named.mdp");
    save_project_archive(&document, &database, &archive).unwrap();
    let reopened = read_project_document_from_archive(&archive).unwrap();
    assert_eq!(
        serde_json::to_value(&reopened).unwrap(),
        serde_json::to_value(&document).unwrap()
    );
    let old = JsonMigrationRegistry::new("project document", "schema_version", 35, &[]);
    assert!(old
        .migrate(serde_json::to_value(&document).unwrap())
        .unwrap_err()
        .to_string()
        .contains(&format!(
            "unsupported project document version: {}",
            PROJECT_DOCUMENT_SCHEMA_VERSION
        )));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn legacy_migration_preserves_every_value_and_never_infers_connections() {
    let mut document = document_with_connections();
    document.sequences.active_mut().unwrap().video_tracks[0].clips[1]
        .effect_image_inputs
        .clear();
    let mut legacy = serde_json::to_value(&document).unwrap();
    legacy["schema_version"] = serde_json::json!(35);
    let expected = serde_json::to_value(&document).unwrap();
    assert_eq!(DOCUMENT_MIGRATIONS.migrate(legacy).unwrap(), expected);
    let decoded: ProjectDocument = serde_json::from_value(expected).unwrap();
    assert!(decoded.sequences.active().unwrap().video_tracks[0]
        .clips
        .iter()
        .all(|clip| clip.effect_image_inputs.is_empty()));
}

#[test]
fn migration_rejects_new_or_malformed_connections_mislabeled_as_legacy() {
    let document = document_with_connections();
    let mut legacy = serde_json::to_value(&document).unwrap();
    legacy["schema_version"] = serde_json::json!(35);
    for value in [
        legacy["sequences"]["sequences"][0]["video_tracks"][0]["clips"][1]["effect_image_inputs"]
            .clone(),
        serde_json::json!([]),
        serde_json::Value::Null,
        serde_json::json!({"unexpected":true}),
    ] {
        let mut candidate = legacy.clone();
        candidate["sequences"]["sequences"][0]["video_tracks"][0]["clips"][1]
            ["effect_image_inputs"] = value;
        let error = DOCUMENT_MIGRATIONS.migrate(candidate).unwrap_err();
        assert!(format!("{error:#}").contains("cannot contain authored image input connections"));
    }
}

#[test]
fn schema36_preserves_both_named_connections_and_integrated_native_titles() {
    let mut document = document_with_connections();
    let track = &mut document.sequences.active_mut().unwrap().video_tracks[0];
    let title = Clip::new_numbers_title("Arial", TimelineTime::ONE, TimelineTime::ONE).unwrap();
    track.add_clip(title).unwrap();
    document.validate().unwrap();
    let root = unique_temp_dir("combined-picture-schema");
    let archive = root.join("combined.mdp");
    let current = serde_json::to_value(&document).unwrap();
    let mut legacy = current.clone();
    legacy["schema_version"] = serde_json::json!(36);
    ttl01_write_title_archive(&archive, &legacy);
    let opened = load_project_archive(&archive, &root.join("opened")).unwrap();
    assert_eq!(opened.source_document_schema_version, 36);
    assert_eq!(serde_json::to_value(&opened.document).unwrap(), current);
    for schema in 37..=42 {
        legacy["schema_version"] = serde_json::json!(schema);
        let error = DOCUMENT_MIGRATIONS.migrate(legacy.clone()).unwrap_err();
        assert!(format!("{error:#}").contains("cannot contain authored image input connections"));
    }
    for previous in [36, 42] {
        let reader =
            JsonMigrationRegistry::new("project document", "schema_version", previous, &[]);
        assert!(reader.migrate(current.clone()).is_err());
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn schema36_develop_titles_receive_only_missing_legacy_decoration_tracks() {
    let mut plain = ttl01_schema35_title_fixture();
    plain["schema_version"] = serde_json::json!(36);
    let root = unique_temp_dir("develop-picture-schema");
    let archive = root.join("develop.mdp");
    ttl01_write_title_archive(&archive, &plain);
    let opened = load_project_archive(&archive, &root.join("opened")).unwrap();
    assert_eq!(opened.source_document_schema_version, 36);
    let current = serde_json::to_value(&opened.document).unwrap();
    let mut stripped = current.clone();
    stripped["schema_version"] = serde_json::json!(36);
    for (path, _) in ttl01_expected_defaults() {
        let main = ttl01_title_fields_mut(&mut stripped, TTL01_MAIN_TITLE_FIELDS)
            .remove(path)
            .unwrap();
        let child = ttl01_title_fields_mut(&mut stripped, TTL01_CHILD_TITLE_FIELDS)
            .remove(path)
            .unwrap();
        assert_ne!(main["track_id"], child["track_id"]);
    }
    assert_eq!(stripped, plain);
    for schema in 36..=42 {
        let mut legacy = current.clone();
        legacy["schema_version"] = serde_json::json!(schema);
        assert_eq!(DOCUMENT_MIGRATIONS.migrate(legacy).unwrap(), current);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn schema36_refuses_partial_or_inconsistent_decoration_layouts() {
    let mut plain = ttl01_schema35_title_fixture();
    plain["schema_version"] = serde_json::json!(36);
    let decorated = DOCUMENT_MIGRATIONS.migrate(plain.clone()).unwrap();
    let mut mixed = plain.clone();
    *mixed.pointer_mut(TTL01_CHILD_TITLE_FIELDS).unwrap() =
        decorated.pointer(TTL01_CHILD_TITLE_FIELDS).unwrap().clone();
    let error = DOCUMENT_MIGRATIONS.migrate(mixed).unwrap_err();
    assert!(format!("{error:#}").contains("mixes incompatible"));
    for (path, _) in ttl01_expected_defaults() {
        let mut partial = plain.clone();
        ttl01_title_fields_mut(&mut partial, TTL01_MAIN_TITLE_FIELDS)
            .insert(path.into(), serde_json::Value::Null);
        let error = DOCUMENT_MIGRATIONS.migrate(partial).unwrap_err();
        assert!(format!("{error:#}").contains("partial decoration"));
    }
}

#[test]
fn archive_publication_refuses_dangling_source_references() {
    let mut document = document_with_connections();
    let root = unique_temp_dir("image-input-refusal");
    let database = root.join("index.db");
    fs::write(&database, b"library fixture").unwrap();
    let archive = root.join("named.mdp");
    save_project_archive(&document, &database, &archive).unwrap();
    let before = fs::read(&archive).unwrap();
    document.sequences.active_mut().unwrap().video_tracks[0].clips.remove(0);
    assert!(document.validate().is_err());
    assert!(save_project_archive(&document, &database, &archive).is_err());
    assert_eq!(fs::read(&archive).unwrap(), before);
    read_project_document_from_archive(&archive).unwrap().validate().unwrap();
    fs::remove_dir_all(root).unwrap();
}
