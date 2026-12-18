@group(0) @binding(0) var<storage, read> source: array<vec4<u32>>;

fn source_bits(position: vec2<u32>, width: u32) -> vec4<u32> {
    return source[position.y * width + position.x];
}
