//! Original, non-tiled color picture with independent integer and float planes.
pub(super) const WIDTH: usize = 32;
pub(super) const HEIGHT: usize = 24;

pub(super) fn write_picture(path: &std::path::Path, include_depth: bool) {
    write(path, include_depth, false);
}

pub(super) fn write_weighted_picture(path: &std::path::Path) {
    write(path, true, true);
}

fn write(path: &std::path::Path, include_depth: bool, weighted: bool) {
    use exr::prelude::{
        AnyChannel, AnyChannels, Blocks, Compression, Encoding, FlatSamples, Image, Layer,
        LayerAttributes, LineOrder, WritableImage,
    };
    let samples = WIDTH * HEIGHT;
    let mut channels = vec![
        AnyChannel::new("R", FlatSamples::F32(vec![0.8; samples])),
        AnyChannel::new("G", FlatSamples::F32(vec![0.2; samples])),
        AnyChannel::new("B", FlatSamples::F32(vec![0.1; samples])),
        AnyChannel::new("Coverage", FlatSamples::F32(vec![0.25; samples])),
        AnyChannel::new(
            "ObjectID",
            FlatSamples::U32(
                (0..samples).map(|i| if i % WIDTH < WIDTH / 2 { 7 } else { 65_543 }).collect(),
            ),
        ),
        AnyChannel::new(
            "MaterialID",
            FlatSamples::U32(
                (0..samples).map(|i| if i / WIDTH < HEIGHT / 2 { 8 } else { 7 }).collect(),
            ),
        ),
    ];
    if include_depth {
        channels.push(AnyChannel::new(
            "Z",
            FlatSamples::F32(
                (0..samples).map(|i| if i % WIDTH < WIDTH / 2 { 2. } else { 8. }).collect(),
            ),
        ));
    }
    let mut attrs = LayerAttributes::default();
    if weighted {
        use exr::prelude::{AttributeValue, Text};
        for (field, value) in [
            ("name", "CryptoObject"),
            ("hash", "MurmurHash3_32"),
            ("conversion", "uint32_to_float32"),
            (
                "manifest",
                r#"{"tile":"3f800000","wall":"3f800001","floor":"3f800002"}"#,
            ),
        ] {
            let name = format!("cryptomatte/c0ffee1/{field}");
            attrs.other.insert(
                Text::from(name.as_str()),
                AttributeValue::Text(Text::from(value)),
            );
        }
        for (name, value) in [
            ("CryptoObject00.R", 1.),
            ("CryptoObject00.G", 0.25),
            ("CryptoObject00.B", f32::from_bits(0x3f800001)),
            ("CryptoObject00.A", 0.125),
            ("CryptoObject01.R", f32::from_bits(0x3f800002)),
            ("CryptoObject01.B", 0.),
            ("CryptoObject01.A", 0.),
        ] {
            channels.push(AnyChannel::new(
                name,
                FlatSamples::F32(vec![value; samples]),
            ));
        }
        channels.push(AnyChannel::new(
            "CryptoObject01.G",
            FlatSamples::F32(
                (0..samples).map(|i| if i % WIDTH < WIDTH / 2 { 0.5 } else { 0. }).collect(),
            ),
        ));
    }
    let layer = Layer::new(
        (WIDTH, HEIGHT),
        attrs,
        Encoding {
            compression: Compression::Uncompressed,
            blocks: Blocks::ScanLines,
            line_order: LineOrder::Increasing,
        },
        AnyChannels::sort(channels.into()),
    );
    Image::from_layer(layer).write().to_file(path).unwrap();
}
