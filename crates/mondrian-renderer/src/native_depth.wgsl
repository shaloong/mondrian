// Original Z is an unassociated numeric plane, never an RGBA image.
// The admitted texture dimensions keep this product within u32.
fn native_camera_depth(plane: texture_2d<f32>, p: vec2u, extent: vec2u) -> f32 {
    let grid = textureDimensions(plane);
    let uv = (p * grid + grid / 2u) / extent;
    let d = textureLoad(plane, uv, 0);
    let valid = d.w == 1. && all(d.yz == vec2f(0.)) && d.x >= 0. && bitcast<u32>(abs(d.x)) < 0x7f800000u;
    return select(-1., d.x, valid);
}
