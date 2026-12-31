//! Original, non-tiled color picture with independent integer and float planes.
pub(super) const WIDTH: usize = 32;
pub(super) const HEIGHT: usize = 24;

pub(super) fn write_picture(path: &std::path::Path, include_depth: bool) {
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
    let layer = Layer::new(
        (WIDTH, HEIGHT),
        LayerAttributes::default(),
        Encoding {
            compression: Compression::Uncompressed,
            blocks: Blocks::ScanLines,
            line_order: LineOrder::Increasing,
        },
        AnyChannels::sort(channels.into()),
    );
    Image::from_layer(layer).write().to_file(path).unwrap();
}
