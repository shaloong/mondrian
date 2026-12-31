use tempfile::TempDir;

use super::*;

// Minimal uncompressed scanline files exercise the production media reader
// without depending on a color encoder that strips non-color samples.
fn attribute(out: &mut Vec<u8>, key: &str, kind: &str, bytes: &[u8]) {
    out.extend(key.bytes());
    out.push(0);
    out.extend(kind.bytes());
    out.push(0);
    out.extend((bytes.len() as u32).to_le_bytes());
    out.extend(bytes);
}

type Channel<'a> = (&'a str, u32, [u32; 8]);

fn floats(name: &str, values: [f32; 8]) -> Channel<'_> {
    (name, 2, values.map(f32::to_bits))
}

fn original(mut channels: Vec<Channel<'_>>) -> (TempDir, NativePlaneSource) {
    for name in ["A", "B", "G", "R"] {
        channels.push(floats(name, [1.0; 8]));
    }
    channels.sort_by_key(|channel| channel.0);
    let mut list = Vec::new();
    for (name, kind, _) in &channels {
        list.extend(name.bytes());
        list.push(0);
        for field in [*kind, 0, 1, 1] {
            list.extend(field.to_le_bytes());
        }
    }
    list.push(0);

    let mut file = vec![0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0];
    attribute(&mut file, "channels", "chlist", &list);
    attribute(&mut file, "compression", "compression", &[0]);
    let bounds =
        |values: [i32; 4]| values.into_iter().flat_map(i32::to_le_bytes).collect::<Vec<_>>();
    attribute(&mut file, "dataWindow", "box2i", &bounds([-1, 1, 2, 2]));
    attribute(&mut file, "displayWindow", "box2i", &bounds([0, 0, 3, 2]));
    attribute(&mut file, "lineOrder", "lineOrder", &[0]);
    attribute(
        &mut file,
        "pixelAspectRatio",
        "float",
        &1.0f32.to_le_bytes(),
    );
    attribute(&mut file, "screenWindowCenter", "v2f", &[0; 8]);
    attribute(
        &mut file,
        "screenWindowWidth",
        "float",
        &1.0f32.to_le_bytes(),
    );
    file.push(0);

    let row_bytes = 4 * channels.len() * 4;
    let first = file.len() + 16;
    for offset in [first, first + 8 + row_bytes] {
        file.extend((offset as u64).to_le_bytes());
    }
    for row in 0..2 {
        file.extend((1 + row as i32).to_le_bytes());
        file.extend((row_bytes as u32).to_le_bytes());
        for (_, _, values) in &channels {
            for bits in &values[4 * row..4 * row + 4] {
                file.extend(bits.to_le_bytes());
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("original.exr");
    std::fs::write(&path, file).unwrap();
    let revision = MediaFileFingerprint::capture(&path);
    (
        dir,
        NativePlaneSource { path, revision, encoded: [4, 3], video_stream: 0 },
    )
}

#[test]
fn channel_extract_selects_only_complete_same_layer_vectors_and_keeps_raw_values() {
    let (_dir, source) = original(vec![
        floats("scene.N.X", [-1.; 8]),
        floats("scene.N.Y", [0.5; 8]),
        floats("scene.N.Z", [1.; 8]),
        floats("scene.Z", [4.; 8]),
        floats("UV.X", [0.4; 8]),
        floats("UV.Y", [0.7; 8]),
        floats("Velocity.X", [2.; 8]),
        floats("Velocity.Y", [-3.; 8]),
        floats("Background.R", [7.; 8]),
        floats("Background.G", [0.25; 8]),
        floats("Background.B", [-4.; 8]),
        floats("Coverage", [0.125; 8]),
    ]);
    for (kind, expected) in [
        (PlaneKind::Depth, [4., 0., 0., 1.]),
        (PlaneKind::SurfaceNormal, [-1., 0.5, 1., 1.]),
        (PlaneKind::Velocity, [2., -3., 0., 1.]),
        (PlaneKind::TextureUv, [0.4, 0.7, 0., 1.]),
        (PlaneKind::BackgroundRgb, [7., 0.25, -4., 1.]),
        (PlaneKind::Coverage, [0.125, 0., 0., 1.]),
    ] {
        let plan = source.plan(kind).unwrap();
        let pixels = plan.decode(|| false).unwrap();
        assert_eq!(pixels[4], expected);
        assert_eq!(pixels[0], [0.; 4]);
    }
}

#[test]
fn channel_extract_rejects_partial_ambiguous_and_lookalike_channels() {
    let (_dir, source) = original(vec![
        floats("N.Z", [1.; 8]),
        floats("layer.N.X", [1.; 8]),
        floats("layer.N.Y", [1.; 8]),
        floats("U", [0.; 8]),
        floats("UV.X", [1.; 8]),
        floats("V", [0.; 8]),
        ("Velocity.X", 0, [0; 8]),
        floats("Velocity.Y", [0.; 8]),
    ]);
    for kind in [
        PlaneKind::Depth,
        PlaneKind::TextureUv,
        PlaneKind::SurfaceNormal,
        PlaneKind::Velocity,
        PlaneKind::BackgroundRgb,
    ] {
        assert!(source.plan(kind).is_err(), "{kind:?}");
    }
}

#[test]
fn native_depth_preserves_zero_and_rejects_invalid_depth_while_clipping_to_original_grid() {
    let (_dir, source) = original(vec![floats(
        "scene.Z",
        [7.0, 0.0, f32::INFINITY, f32::NAN, 3.0, 500.0, -0.01, 7.0],
    )]);
    let plan = source.plan(PlaneKind::Depth).unwrap();
    assert_eq!(plan.encoded(), [4, 3]);
    assert_eq!(plan.kind(), PlaneKind::Depth);
    let mut expected = vec![[0.0; 4]; 12];
    expected[4] = [0.0, 0.0, 0.0, 1.0];
    expected[8] = [500.0, 0.0, 0.0, 1.0];
    expected[10] = [7.0, 0.0, 0.0, 1.0];
    assert_eq!(plan.decode(|| false).unwrap(), expected);
    assert_eq!(plan.working_set_bytes(), plan.decode_bytes + 12 * 16);
    let fog = source.plan(PlaneKind::FogDepth).unwrap().decode(|| false).unwrap();
    expected[5] = [0., 1., 0., 1.];
    assert_eq!(
        fog, expected,
        "only positive infinity is a visible far plane"
    );
}

#[test]
fn native_ids_keep_all_bits_and_use_only_matching_optional_coverage() {
    let (_dir, source) = original(vec![
        (
            "pass.object_id",
            0,
            [0, u32::MAX, 0xdead_beef, 0, 0, 0, 1 << 24, (1 << 24) + 1],
        ),
        ("MaterialID", 0, [17; 8]),
        floats("pass.coverage", [0.5; 8]),
        floats("Coverage", [0.0; 8]),
    ]);
    let plan = source.plan(PlaneKind::ObjectId { coverage: true }).unwrap();
    let output = plan.decode(|| false).unwrap();
    assert_eq!(output[4], [65535.0, 65535.0, 0.5, 1.0]);
    assert_eq!(output[5], [0xbeef as f32, 0xdead as f32, 0.5, 1.0]);
    assert_eq!(output[6], [0.0, 0.0, 0.5, 1.0]);
    assert_eq!(output[7], [0.0; 4]);
    assert_ne!(output[9], output[10]);
    let no_coverage = source.plan(PlaneKind::ObjectId { coverage: false }).unwrap();
    assert_eq!(
        no_coverage.decode(|| false).unwrap()[4],
        [65535.0, 65535.0, 1.0, 1.0]
    );
    assert_eq!(
        plan.working_set_bytes(),
        no_coverage.working_set_bytes() + 32
    );
    let material = source.plan(PlaneKind::MaterialId { coverage: true }).unwrap();
    assert_eq!(material.decode(|| false).unwrap()[4], [17.0, 0.0, 0.0, 1.0]);
}

#[test]
fn native_plan_never_substitutes_color_or_ranks_ambiguous_candidates() {
    let (_dir, source) = original(vec![
        floats("left.Z", [1.0; 8]),
        ("right.Z", 0, [1; 8]),
        ("left.ObjectID", 0, [123; 8]),
        floats("right.Coverage", [0.5; 8]),
        floats("Material_ID", [123.0; 8]),
    ]);
    assert!(matches!(
        source.plan(PlaneKind::Depth),
        Err(NativePlaneError::Ambiguous("Z"))
    ));
    assert!(matches!(
        source.plan(PlaneKind::ObjectId { coverage: true }),
        Err(NativePlaneError::Missing("Coverage"))
    ));
    assert!(source.plan(PlaneKind::ObjectId { coverage: false }).is_ok());
    assert!(matches!(
        source.plan(PlaneKind::MaterialId { coverage: false }),
        Err(NativePlaneError::Precision("MaterialID"))
    ));

    let (_dir, color) = original(vec![]);
    assert!(matches!(
        color.plan(PlaneKind::Depth),
        Err(NativePlaneError::Missing("Z"))
    ));
    assert!(matches!(
        color.plan(PlaneKind::ObjectId { coverage: false }),
        Err(NativePlaneError::Missing("ObjectID"))
    ));
}

#[test]
fn native_plan_rejects_stale_revisions_wrong_grid_stream_and_cancellation() {
    let (_dir, mut source) = original(vec![floats("Z", [1.0; 8])]);
    let plan = source.plan(PlaneKind::Depth).unwrap();
    assert!(matches!(
        plan.decode(|| true),
        Err(NativePlaneError::Media(PlaneError::Cancelled))
    ));
    source.video_stream = 1;
    assert!(matches!(
        source.plan(PlaneKind::Depth),
        Err(NativePlaneError::Stream)
    ));
    source.video_stream = 0;
    source.encoded = [2, 2];
    assert!(matches!(
        source.plan(PlaneKind::Depth),
        Err(NativePlaneError::Media(PlaneError::GridMismatch))
    ));
    std::fs::write(&source.path, b"new revision").unwrap();
    assert!(matches!(
        plan.decode(|| false),
        Err(NativePlaneError::Media(PlaneError::SourceChanged))
    ));
    assert_eq!(conversion_budget([8192, 8192], 0).unwrap(), MAX_PLAN_BYTES);
    assert!(conversion_budget([8192, 8192], 1).is_err());
    assert!(conversion_budget([u32::MAX, u32::MAX], usize::MAX).is_err());
}

#[test]
fn native_coverage_validates_only_used_samples_and_is_never_silently_clamped() {
    for invalid in [f32::NAN, f32::NEG_INFINITY, -0.01, 1.01] {
        let (_dir, source) = original(vec![
            ("ObjectID", 0, [2; 8]),
            floats("Coverage", [invalid; 8]),
        ]);
        let plan = source.plan(PlaneKind::ObjectId { coverage: true }).unwrap();
        assert!(matches!(
            plan.decode(|| false),
            Err(NativePlaneError::InvalidCoverage)
        ));
        let without = source.plan(PlaneKind::ObjectId { coverage: false }).unwrap();
        assert_eq!(without.decode(|| false).unwrap()[4][2], 1.0);
    }
}
