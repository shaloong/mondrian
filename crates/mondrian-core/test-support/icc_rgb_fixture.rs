/// Build a matrix-shaper ICC fixture with D50-adapted sRGB colorants.
/// Supply the gamma exponent as the raw unsigned 8.8 curve value.
pub fn matrix_profile(gamma: u16, media_white: [f64; 3], image_state: Option<[u8; 4]>) -> Vec<u8> {
    let mut curve = b"curv\0\0\0\0\0\0\0\x01".to_vec();
    curve.extend(gamma.to_be_bytes());
    curve.extend([0; 2]);
    profile_with_curve(curve, media_white, image_state)
}

/// Build the D50 fixture with the piecewise sRGB transfer curve.
pub fn srgb_profile() -> Vec<u8> {
    let mut curve = b"para\0\0\0\0\0\x03\0\0".to_vec();
    curve.extend(
        [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045]
            .into_iter()
            .flat_map(fixed),
    );
    profile_with_curve(curve, [0.9642, 1.0, 0.8249], None)
}

fn fixed(value: f64) -> [u8; 4] {
    ((value * 65536.0).round() as i32).to_be_bytes()
}

fn profile_with_curve(
    curve: Vec<u8>,
    media_white: [f64; 3],
    image_state: Option<[u8; 4]>,
) -> Vec<u8> {
    const D50: [f64; 3] = [0.9642, 1.0, 0.8249];
    let xyz = |values: [f64; 3]| {
        let mut tag = b"XYZ \0\0\0\0".to_vec();
        tag.extend(values.into_iter().flat_map(fixed));
        tag
    };
    let mut tags = vec![
        (*b"wtpt", xyz(media_white)),
        (*b"rXYZ", xyz([0.436_075, 0.222_505, 0.013_932])),
        (*b"gXYZ", xyz([0.385_065, 0.716_879, 0.097_105])),
        (*b"bXYZ", xyz([0.143_080, 0.060_617, 0.714_173])),
        (*b"rTRC", curve.clone()),
        (*b"gTRC", curve.clone()),
        (*b"bTRC", curve),
    ];
    if let Some(state) = image_state {
        let mut tag = b"sig \0\0\0\0".to_vec();
        tag.extend(state);
        tags.push((*b"ciis", tag));
    }

    let mut bytes = vec![0; 132 + tags.len() * 12];
    bytes[8..12].copy_from_slice(&[4, 0x30, 0, 0]);
    bytes[12..24].copy_from_slice(b"mntrRGB XYZ ");
    bytes[36..40].copy_from_slice(b"acsp");
    for (index, value) in D50.into_iter().enumerate() {
        bytes[68 + 4 * index..72 + 4 * index].copy_from_slice(&fixed(value));
    }
    bytes[128..132].copy_from_slice(&(tags.len() as u32).to_be_bytes());
    for (index, (signature, tag)) in tags.into_iter().enumerate() {
        let entry = 132 + index * 12;
        let offset = (bytes.len() as u32).to_be_bytes();
        bytes[entry..entry + 4].copy_from_slice(&signature);
        bytes[entry + 4..entry + 8].copy_from_slice(&offset);
        bytes[entry + 8..entry + 12].copy_from_slice(&(tag.len() as u32).to_be_bytes());
        bytes.extend(tag);
    }
    let length = (bytes.len() as u32).to_be_bytes();
    bytes[..4].copy_from_slice(&length);
    bytes
}
