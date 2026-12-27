@group(0) @binding(0) var source: texture_2d<f32>;
fn source_bits(position: vec2<u32>, width: u32) -> vec4<u32> {
    return bitcast<vec4<u32>>(textureLoad(source, vec2<i32>(position), 0));
}
