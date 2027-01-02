use std::fs;
use std::path::PathBuf;

use exr::prelude::{
    f16, AnyChannel, AnyChannels, AttributeValue, Blocks, Compression, Encoding, FlatSamples,
    Image, ImageAttributes, IntegerBounds, Layer, LayerAttributes, LineOrder, Text, Vec2,
    WritableImage,
};

use super::*;
use crate::named_plane::PlaneSamples;

const MANIFEST: &str =
    r#"{"floor":"3f800000","floor edge":"3F800001","wall":"ff800043","\u96ea":"00000017"}"#;
const N: usize = 7 * 5;
type Channels = Vec<AnyChannel<FlatSamples>>;
type Part = Layer<AnyChannels<FlatSamples>>;

fn rank(prefix: &str, ids: [u32; 2], weights: [f32; 2]) -> Channels {
    let values = [
        FlatSamples::F32(vec![f32::from_bits(ids[0]); N]),
        FlatSamples::F32(vec![weights[0]; N]),
        FlatSamples::F32(vec![f32::from_bits(ids[1]); N]),
        FlatSamples::F16(vec![f16::from_f32(weights[1]); N]),
    ];
    ["R", "G", "B", "A"]
        .into_iter()
        .zip(values)
        .map(|(suffix, data)| AnyChannel::new(format!("{prefix}{suffix}").as_str(), data))
        .collect()
}

fn part(name: &str, manifest: Option<&str>, channels: Channels) -> Part {
    let mut attrs = LayerAttributes::named(name).with_position(Vec2(-1, 2));
    let mut attr = |key: &str, value: &str| {
        let path = format!("cryptomatte/00175ac/{key}");
        attrs.other.insert(
            Text::from(path.as_str()),
            AttributeValue::Text(Text::from(value)),
        );
    };
    attr("name", "CryptoObject");
    attr("hash", "MurmurHash3_32");
    attr("conversion", "uint32_to_float32");
    if let Some(data) = manifest {
        attr("manifest", data)
    } else {
        attr("manif_file", "outside.json")
    }
    let encoding = Encoding {
        compression: Compression::ZIP16,
        blocks: Blocks::Tiles(Vec2(3, 2)),
        line_order: LineOrder::Unspecified,
    };
    Layer::new((7, 5), attrs, encoding, AnyChannels::sort(channels.into()))
}

fn write(parts: Vec<Part>) -> (tempfile::TempDir, PathBuf, PlaneCatalog) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ranked.exr");
    let attrs = ImageAttributes::new(IntegerBounds::new(Vec2(0, 0), Vec2(12, 10)));
    Image::from_layers(attrs, parts).write().to_file(&path).unwrap();
    let catalog =
        PlaneCatalog::probe(&path, mondrian_core::MediaFileFingerprint::capture(&path)).unwrap();
    (dir, path, catalog)
}

fn layers() -> Channels {
    let mut data = rank("CryptoObject00.", [0x3f80_0000, 0x3f80_0001], [0.125, 0.25]);
    data.extend(rank(
        "CryptoObject01.",
        [0xff00_0043, 0x0080_0017],
        [0.125, 0.375],
    ));
    data
}

#[test]
fn multi_id_named_plane_reduces_float_bits_and_both_pairs_across_tiles() {
    let (_dir, path, catalog) = write(vec![part("Scene", Some(MANIFEST), layers())]);
    let streams = catalog.id_layers().unwrap();
    assert_eq!(streams.len(), 1);
    let layer = &streams[0];
    assert_eq!(layer.name(), "CryptoObject");
    assert!(layer.has_embedded_manifest());
    let selected = layer
        .resolve(&[
            IdSelector::Name("wall"),
            IdSelector::Name("雪"),
            IdSelector::from_hex("0x3F800001").unwrap(),
            IdSelector::Name("floor edge"),
        ])
        .unwrap();
    assert_eq!(selected.id_bits(), &[0x0080_0017, 0x3f80_0001, 0xff00_0043]);
    assert_eq!(
        selected.data_window(),
        PlaneWindow { origin: [-1, 2], size: [7, 5] }
    );
    selected.validate_primary_grid([12, 10]).unwrap();
    assert!(matches!(
        selected.validate_primary_grid([7, 5]),
        Err(PlaneError::GridMismatch)
    ));
    let budget = selected.working_set_bytes();
    assert_eq!(budget, catalog.working_set_bytes(&[0]).unwrap());
    assert_eq!(selected.decode(&path, budget, || false).unwrap(), [0.75; N]);
    assert!(
        matches!(selected.decode(&path,budget-1,||false),Err(PlaneError::Budget{required,..}) if required==budget)
    );

    let index = catalog.channels().iter().position(|ch| ch.name == "CryptoObject01.R").unwrap();
    let raw = catalog.decode(&path, &[index], usize::MAX, || false).unwrap();
    assert!(
        matches!(&raw[0],PlaneSamples::Float(ids) if ids.iter().all(|v|v.to_bits()==0xff00_0043))
    );
}

#[test]
fn multi_id_named_plane_supports_multipart_and_rejects_cross_grid_or_part_ambiguity() {
    let first = || {
        part(
            "CryptoObject00",
            Some(MANIFEST),
            rank("", [0x3f80_0000, 0], [0.375, 0.]),
        )
    };
    let last = || {
        part(
            "CryptoObject01",
            Some(MANIFEST),
            rank("", [0x3f80_0001, 0xff00_0043], [0.25, 0.125]),
        )
    };
    let (_dir, path, catalog) = write(vec![last(), first()]);
    let ids = [IdSelector::Name("floor"), IdSelector::Name("wall")];
    let plan = catalog.id_layers().unwrap()[0].resolve(&ids).unwrap();
    assert_eq!(plan.decode(&path, usize::MAX, || false).unwrap(), [0.5; N]);
    let mut shifted = last();
    shifted.attributes.layer_position.0 += 1;
    let (_dir, _, bad) = write(vec![first(), shifted]);
    assert!(matches!(
        bad.id_layers().unwrap()[0].resolve(&ids),
        Err(PlaneError::GridMismatch)
    ));
    let (_dir, _, bad) = write(vec![first(), part("Other", Some(MANIFEST), layers())]);
    assert!(matches!(
        bad.id_layers().unwrap()[0].resolve(&ids),
        Err(PlaneError::Invalid("duplicate ID component"))
    ));
}

#[test]
fn multi_id_named_plane_never_reads_external_manifests_and_bounds_selection() {
    let (dir, path, catalog) = write(vec![part("Scene", None, layers())]);
    fs::write(dir.path().join("outside.json"), MANIFEST).unwrap();
    let streams = catalog.id_layers().unwrap();
    let layer = &streams[0];
    assert!(!layer.has_embedded_manifest());
    assert!(matches!(
        layer.resolve(&[IdSelector::Name("wall")]),
        Err(PlaneError::Selection)
    ));
    assert!(matches!(layer.resolve(&[]), Err(PlaneError::Selection)));
    assert!(matches!(
        layer.resolve(&[IdSelector::Hash(0); MAX_SELECTION + 1]),
        Err(PlaneError::Selection)
    ));
    for bad in ["+1234567", "0x0123", "0x++00ff00", "xyzabcde", "3f8000000"] {
        assert!(IdSelector::from_hex(bad).is_err());
    }
    let selected = layer.resolve(&[IdSelector::from_hex("FF800043").unwrap()]).unwrap();
    assert_eq!(
        selected.decode(&path, usize::MAX, || false).unwrap(),
        [0.125; N]
    );
}

#[test]
fn multi_id_named_plane_refuses_malformed_or_colliding_manifest_and_incomplete_layout() {
    for malformed in [
        r#"{"x":"ab000000","x":"ab000001"}"#,
        r#"{"x":"ff800043","y":"ff000043"}"#,
        r#"{"x":0}"#,
        r#"{"x":"00000001"}garbage"#,
        r#"{"x":"0x808080"}"#,
        r#"[]"#,
    ] {
        let (_dir, _, catalog) = write(vec![part("Scene", Some(malformed), layers())]);
        assert!(matches!(
            catalog.id_layers().unwrap()[0].resolve(&[IdSelector::Name("x")]),
            Err(PlaneError::Invalid("ID manifest"))
        ));
    }
    let (_dir, _, catalog) = write(vec![part("Scene", Some(MANIFEST), layers())]);
    assert!(catalog.id_layers().unwrap()[0]
        .resolve(&[IdSelector::Hash(0xff00_0043)])
        .is_err());
    let mut missing = layers();
    missing.pop();
    let mut half = layers();
    half[0].sample_data = FlatSamples::F16(vec![f16::ZERO; N]);
    let mut gap = layers();
    gap.extend(rank("CryptoObject03.", [0, 0], [0., 0.]));
    for fragmented in [missing, half, gap] {
        let (_dir, _, catalog) = write(vec![part("Scene", Some(MANIFEST), fragmented)]);
        assert!(catalog.id_layers().unwrap()[0].resolve(&[IdSelector::Name("floor")]).is_err());
    }
}

#[test]
fn multi_id_named_plane_rejects_corrupt_weight_or_identifier_even_on_other_objects() {
    for (other, weight) in [
        (0x3f80_0001, -0.1),
        (0x3f80_0001, 1.01),
        (0x3f80_0001, f32::NAN),
        (0x7f80_0024, 0.1),
    ] {
        let channels = rank("CryptoObject00.", [other, 0x3f80_0000], [weight, 0.125]);
        let (_dir, path, catalog) = write(vec![part("Scene", Some(MANIFEST), channels)]);
        let plan = catalog.id_layers().unwrap()[0].resolve(&[IdSelector::Name("floor")]).unwrap();
        assert!(matches!(
            plan.decode(&path, usize::MAX, || false),
            Err(PlaneError::Invalid(_))
        ));
    }
}

#[test]
fn multi_id_named_plane_never_mixes_view_manifests_or_ranks() {
    let mut main = part("base", Some(MANIFEST), layers());
    main.attributes.view_name = Some(Text::from("left"));
    let mut other = part("secondary", Some(r#"{"floor":"40000000"}"#), layers());
    other.attributes.view_name = Some(Text::from("right"));
    let (_dir, path, catalog) = write(vec![main, other]);
    let plan = catalog.id_layers().unwrap()[0].resolve(&[IdSelector::Name("floor")]).unwrap();
    assert_eq!(plan.id_bits(), &[0x3f800000]);
    assert_eq!(
        plan.decode(&path, usize::MAX, || false).unwrap(),
        [0.125; N]
    );

    let mut main = part("base", Some(MANIFEST), rank("Other00.", [0; 2], [0.; 2]));
    main.attributes.view_name = Some(Text::from("left"));
    let mut other = part("secondary", Some(MANIFEST), layers());
    other.attributes.view_name = Some(Text::from("right"));
    let (_dir, _path, catalog) = write(vec![main, other]);
    assert!(catalog.id_layers().unwrap()[0].resolve(&[IdSelector::Name("floor")]).is_err());
}

#[test]
fn multi_id_named_plane_stops_before_publishing_a_partial_or_stale_reduction() {
    let (_dir, path, catalog) = write(vec![part("Scene", Some(MANIFEST), layers())]);
    let plan = catalog.id_layers().unwrap()[0].resolve(&[IdSelector::Name("floor")]).unwrap();
    let mut calls = 0;
    assert!(matches!(
        plan.decode(&path, usize::MAX, || {
            calls += 1;
            calls == 5
        }),
        Err(PlaneError::Cancelled)
    ));
    fs::rename(&path, path.with_extension("old")).unwrap();
    fs::copy(path.with_extension("old"), &path).unwrap();
    assert!(matches!(
        plan.decode(&path, usize::MAX, || false),
        Err(PlaneError::SourceChanged)
    ));
}
