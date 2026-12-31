use std::fs;
use std::path::PathBuf;

use exr::prelude::{
    f16, AnyChannel, AnyChannels, AttributeValue, Blocks, Compression, Encoding, FlatSamples,
    Image, ImageAttributes, IntegerBounds, Layer, LayerAttributes, LineOrder, Text, Vec2,
    WritableImage,
};
use tempfile::TempDir;

use super::*;

type TestLayer = Layer<AnyChannels<FlatSamples>>;

fn layer(name: &str, encoding: Encoding, offset: Vec2<i32>) -> TestLayer {
    let mut attrs = LayerAttributes::named(name).with_position(offset);
    attrs.other.insert(
        Text::from("objects/list"),
        AttributeValue::Text(Text::from("37=river")),
    );
    let mut depth: Vec<_> = (0..175).map(|i| i as f32 * 0.125 - 4.0).collect();
    depth[..4].copy_from_slice(&[
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::from_bits(0x7fc0_0123),
        -0.0,
    ]);
    let half: Vec<_> = (0..175).map(|i| f16::from_f32(i as f32 * 0.5)).collect();
    let ids: Vec<_> = (0..175).map(|i| u32::MAX - i).collect();
    let channels = vec![
        AnyChannel::new("Z", FlatSamples::F32(depth)),
        AnyChannel::new("mask.coverage", FlatSamples::F16(half)),
        AnyChannel::new("ID", FlatSamples::U32(ids)),
    ];
    Layer::new((7, 25), attrs, encoding, AnyChannels::sort(channels.into()))
}

fn write(layers: Vec<TestLayer>, origin: Vec2<i32>) -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("planes.exr");
    let mut display = ImageAttributes::new(IntegerBounds::new(origin, Vec2(12, 32)));
    display.pixel_aspect = 1.25;
    Image::from_layers(display, layers).write().to_file(&path).unwrap();
    (dir, path)
}

fn fixture() -> (TempDir, PathBuf) {
    write(
        vec![layer("front", Encoding::SMALL_LOSSLESS, Vec2(-2, 3))],
        Vec2(0, 0),
    )
}

fn probe(path: &Path) -> Result<PlaneCatalog, PlaneError> {
    PlaneCatalog::probe(path, MediaFileFingerprint::capture(path))
}

#[test]
fn native_planes_preserve_exact_integer_ids_float_bits_and_window_origin() {
    let (_dir, path) = fixture();
    let catalog = probe(&path).unwrap();
    let channels = catalog.channels();
    assert_eq!(channels.len(), 3);
    assert_eq!(channels[0].kind, PlaneKind::U32);
    assert_eq!(channels[1].kind, PlaneKind::F32);
    assert_eq!(channels[2].kind, PlaneKind::F16);
    assert_eq!(channels[1].layer.as_deref(), Some("front"));
    assert_eq!(channels[1].name, "Z");
    assert_eq!(channels[2].name, "mask.coverage");
    assert_eq!(channels[0].pixel_aspect, 1.25);
    assert_eq!(
        catalog.text_attribute(0, "objects/list"),
        Some(&b"37=river"[..])
    );
    channels[1].validate_primary_grid([12, 32]).unwrap();
    assert!(matches!(
        channels[1].validate_primary_grid([7, 25]),
        Err(PlaneError::GridMismatch)
    ));
    let window = channels[1].data_window;
    assert_eq!(window.origin, [-2, 3]);
    assert_eq!(window.size, [7, 25]);
    assert_eq!(window.index([0, 3]), Some(2));
    assert_eq!(window.index([4, 27]), Some(174));
    assert_eq!(window.index([0, 2]), None);
    assert_eq!(window.index([5, 27]), None);
    assert_eq!(window.index([i32::MAX, i32::MIN]), None);
    let samples = catalog.decode(&path, &[1, 2, 0], usize::MAX, || false).unwrap();
    let [PlaneSamples::Float(depth), PlaneSamples::Float(coverage), PlaneSamples::Uint(ids)] =
        samples.as_slice()
    else {
        panic!("wrong plane type or order");
    };
    assert_eq!(depth.len(), 175);
    assert_eq!(depth[0], f32::INFINITY);
    assert_eq!(depth[1], f32::NEG_INFINITY);
    assert_eq!(depth[2].to_bits(), 0x7fc0_0123);
    assert_eq!(depth[3].to_bits(), (-0.0f32).to_bits());
    for i in 0..175 {
        if i >= 4 {
            assert_eq!(depth[i], i as f32 * 0.125 - 4.0);
        }
        assert_eq!(coverage[i], i as f32 * 0.5);
        assert_eq!(ids[i], u32::MAX - i as u32);
    }
}

#[test]
fn native_planes_clip_translation_only_when_binding_to_the_primary_grid() {
    let (_dir, path) = write(
        vec![layer("front", Encoding::FAST_LOSSLESS, Vec2(-1, -1))],
        Vec2(-2, -5),
    );
    let catalog = probe(&path).unwrap();
    let channel = &catalog.channels()[0];
    assert_eq!(channel.display_window.origin, [-2, -5]);
    assert!(matches!(
        channel.validate_primary_grid([12, 32]),
        Err(PlaneError::GridMismatch)
    ));
    let samples = catalog.decode(&path, &[0], usize::MAX, || false).unwrap();
    assert!(matches!(&samples[0], PlaneSamples::Uint(ids) if ids[0] == u32::MAX));
}

#[test]
fn native_planes_cover_edge_tiles_and_decreasing_scanlines() {
    for encoding in [
        Encoding {
            compression: Compression::RLE,
            blocks: Blocks::Tiles(Vec2(4, 6)),
            line_order: LineOrder::Unspecified,
        },
        Encoding {
            compression: Compression::PIZ,
            blocks: Blocks::Tiles(Vec2(6, 23)),
            line_order: LineOrder::Unspecified,
        },
        Encoding {
            compression: Compression::ZIP1,
            blocks: Blocks::ScanLines,
            line_order: LineOrder::Decreasing,
        },
        Encoding {
            compression: Compression::Uncompressed,
            blocks: Blocks::ScanLines,
            line_order: LineOrder::Increasing,
        },
    ] {
        let (_dir, path) = write(vec![layer("left", encoding, Vec2(3, 1))], Vec2(0, 0));
        let catalog = probe(&path).unwrap();
        let expected = PlaneSamples::Uint((0..175).map(|i| u32::MAX - i).collect());
        assert_eq!(
            catalog.decode(&path, &[0], usize::MAX, || false).unwrap(),
            vec![expected]
        );
    }
}

#[test]
fn native_plane_decode_reads_only_selected_parts_and_rejects_cross_part_offsets() {
    let (_dir, path) = write(
        vec![
            layer("left", Encoding::SMALL_LOSSLESS, Vec2(0, 0)),
            layer("right", Encoding::FAST_LOSSLESS, Vec2(2, 3)),
        ],
        Vec2(0, 0),
    );
    let catalog = probe(&path).unwrap();
    let channels = catalog.channels();
    assert_eq!(channels[1].name, channels[4].name);
    assert_ne!(channels[1].layer, channels[4].layer);
    assert_eq!(channels[4].part, 1);
    assert_eq!(channels[4].data_window.origin, [2, 3]);
    let offset = catalog.0.offset_tables_start as usize;
    let mut bytes = fs::read(&path).unwrap();
    bytes.copy_within(offset..offset + 8, offset + 16);
    fs::write(&path, bytes).unwrap();
    let replaced = probe(&path).unwrap();
    assert!(replaced.decode(&path, &[1], usize::MAX, || false).is_ok());
    assert!(matches!(
        replaced.decode(&path, &[1, 4], usize::MAX, || false),
        Err(PlaneError::Invalid("block part"))
    ));
}

#[test]
fn native_plane_budget_selection_and_cancellation_are_enforced_before_publication() {
    let (_dir, path) = fixture();
    let catalog = probe(&path).unwrap();
    for selection in [&[][..], &[1, 1], &[3], &[usize::MAX]] {
        assert!(matches!(
            catalog.working_set_bytes(selection),
            Err(PlaneError::Selection)
        ));
    }
    let one = catalog.working_set_bytes(&[1]).unwrap();
    assert_eq!(catalog.working_set_bytes(&[0, 1]).unwrap(), one + 175 * 4);
    assert!(
        matches!(catalog.decode(&path,&[1],one-1,||false), Err(PlaneError::Budget { required, .. }) if required == one)
    );
    assert!(catalog.decode(&path, &[1], one, || false).is_ok());
    let mut calls = 0;
    let error = catalog.decode(&path, &[1], one, || {
        calls += 1;
        calls == 5
    });
    assert!(matches!(error, Err(PlaneError::Cancelled)));
}

#[test]
fn native_planes_reject_missing_or_replaced_revision_even_during_decode() {
    let (_dir, path) = fixture();
    assert!(matches!(
        PlaneCatalog::probe(&path, MediaFileFingerprint::default()),
        Err(PlaneError::SourceChanged)
    ));
    let catalog = probe(&path).unwrap();
    let mut moved = false;
    let mut calls = 0;
    let result = catalog.decode(&path, &[0], usize::MAX, || {
        calls += 1;
        if calls == 3 {
            fs::rename(&path, path.with_extension("old")).unwrap();
            fs::copy(path.with_extension("old"), &path).unwrap();
            moved = true;
        }
        false
    });
    assert!(moved);
    assert!(matches!(result, Err(PlaneError::SourceChanged)));
    assert!(matches!(
        catalog.decode(&path, &[0], usize::MAX, || false),
        Err(PlaneError::SourceChanged)
    ));
}

#[test]
fn native_planes_reject_repeated_blocks_misaligned_rows_and_truncation() {
    let (_dir, path) = fixture();
    let table = probe(&path).unwrap().0.offset_tables_start as usize;
    let original = fs::read(&path).unwrap();
    let mut bytes = original.clone();
    bytes.copy_within(table..table + 8, table + 8);
    fs::write(&path, bytes).unwrap();
    assert!(matches!(
        probe(&path).unwrap().decode(&path, &[0], usize::MAX, || false),
        Err(PlaneError::Invalid("overlapping blocks"))
    ));
    let first = u64::from_le_bytes(original[table..table + 8].try_into().unwrap()) as usize;
    let mut bytes = original.clone();
    bytes[first..first + 4].copy_from_slice(&4_i32.to_le_bytes());
    fs::write(&path, bytes).unwrap();
    assert!(matches!(
        probe(&path).unwrap().decode(&path, &[0], usize::MAX, || false),
        Err(PlaneError::Invalid("scanline position"))
    ));
    fs::write(&path, &original[..original.len() - 1]).unwrap();
    assert!(probe(&path).unwrap().decode(&path, &[0], usize::MAX, || false).is_err());
}

#[test]
fn native_planes_refuse_precision_loss_and_hidden_channels() {
    let encoding = Encoding {
        compression: Compression::PXR24,
        ..Encoding::SMALL_LOSSLESS
    };
    let (_dir, path) = write(vec![layer("depth", encoding, Vec2(0, 0))], Vec2(0, 0));
    assert!(matches!(probe(&path), Err(PlaneError::Unsupported(_))));

    let (_dir, path) = fixture();
    let mut bytes = fs::read(&path).unwrap();
    let marker = b"channels\0chlist\0";
    let list_start =
        bytes.windows(marker.len()).position(|b| b == marker).unwrap() + marker.len() + 4;
    // The U32 ID descriptor occupies 3 name bytes and 16 fixed bytes.
    bytes[list_start + 19] = 0;
    fs::write(&path, bytes).unwrap();
    assert!(matches!(
        probe(&path),
        Err(PlaneError::Invalid("channel name"))
    ));
}

#[test]
fn native_plane_headers_reject_ambiguous_attributes_and_oversized_grids() {
    let (_dir, path) = fixture();
    let original = fs::read(&path).unwrap();
    let key = b"displayWindow\0box2i\0";
    let position = original.windows(key.len()).position(|value| value == key).unwrap();
    let value_start = position + key.len() + 4;
    let mut bytes = original.clone();
    bytes[value_start + 8..value_start + 12].copy_from_slice(&32768_i32.to_le_bytes());
    fs::write(&path, &bytes).unwrap();
    assert!(matches!(
        probe(&path),
        Err(PlaneError::Limit("window dimensions"))
    ));
    let mut bytes = original.clone();
    bytes.splice(
        position..position,
        original[position..value_start + 16].iter().copied(),
    );
    fs::write(&path, bytes).unwrap();
    assert!(matches!(
        probe(&path),
        Err(PlaneError::Invalid("duplicate header attribute"))
    ));
    let mut bytes = original.clone();
    bytes[value_start - 4..value_start].copy_from_slice(&u32::MAX.to_le_bytes());
    fs::write(&path, bytes).unwrap();
    assert!(matches!(
        probe(&path),
        Err(PlaneError::Limit("header size"))
    ));
}
