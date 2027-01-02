// Shared float_pair.wgsl provides round32. All discontinuous decisions
// use explicit scalar rounding before an add or subtract can contract.
struct Card {
    u: vec4f,
    v: vec4f,
    w: vec4f,
    depth: vec4f,
    illumination: vec4f,
    links: vec4u,
}
@group(0) @binding(0) var front: texture_2d<f32>;
@group(0) @binding(1) var output_image: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> data: array<vec4u,32>;
@group(0) @binding(3) var<storage,read_write> bins: array<atomic<u32>>;
@group(0) @binding(4) var<storage,read_write> cards: array<Card>;
@group(0) @binding(5) var back: texture_2d<f32>;
@group(0) @binding(6) var gradient_a: texture_2d<f32>;
@group(0) @binding(7) var gradient_b: texture_2d<f32>;
