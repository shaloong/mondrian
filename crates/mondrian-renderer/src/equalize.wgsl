// The first pass visits each texel once. Only occupied bins of a 64x64
// tile contend for global counters. The scan and remap are separate dispatches.
struct Controls {
    mode: u32,
    blend: f32,
    channels: u32,
    padding: u32,
}
struct Tables {
    counts: array<atomic<u32>, 768>,
    lut: array<f32, 768>,
}
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var output_image: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> controls: Controls;
@group(0) @binding(3) var<storage, read_write> tables: Tables;

const INDEPENDENT = 0u;
const BRIGHTNESS = 1u;

// Half steps round up. Neither ties-to-even nor adding 0.5 to a sample
// immediately below a half step gives the authored integer quantizer.
fn levels(rgb: vec3f) -> vec3u {
    let value = clamp(rgb, vec3f(0.), vec3f(1.)) * 255.;
    let base = vec3u(value);
    return base + select(vec3u(0u), vec3u(1u), value >= vec3f(base) + vec3f(0.5));
}

fn brightness(bins: vec3u) -> f32 {
    // Commit the individual f32 products before summing. A fused operation
    // can move a sample to an adjacent bin and change the entire CDF.
    let products = vec3f(bins) * vec3f(0.2126, 0.7152, 0.0722);
    let rounded = bitcast<vec3f>(bitcast<vec3u>(products) & vec3u(0x7fffffffu));
    let rg = bitcast<f32>(bitcast<u32>(rounded.r + rounded.g) & 0x7fffffffu);
    return rg + rounded.b;
}

fn brightness_bin(level: f32) -> u32 {
    let base = u32(level);
    return base + select(0u, 1u, level >= f32(base) + 0.5);
}

var<workgroup> tile: array<atomic<u32>, 768>;

@compute @workgroup_size(16, 16)
fn histogram(@builtin(workgroup_id) group: vec3u,
             @builtin(local_invocation_id) id: vec3u,
             @builtin(local_invocation_index) lane: u32) {
    let dims = textureDimensions(image);
    let start = group.xy * 64u + id.xy;
    for (var y = 0u; y < 64u; y += 16u) {
        for (var x = 0u; x < 64u; x += 16u) {
            let p = start + vec2u(x,y);
            if any(p >= dims) { continue; }
            let pixel = textureLoad(image, p, 0);
            if !(pixel.a > 0.) { continue; }
            let bins = levels(pixel.rgb);
            if controls.mode == BRIGHTNESS {
                atomicAdd(&tile[brightness_bin(brightness(bins))], 1u);
            } else {
                let stride = select(0u, 256u, controls.mode == INDEPENDENT);
                atomicAdd(&tile[bins.r], 1u);
                atomicAdd(&tile[bins.g + stride], 1u);
                atomicAdd(&tile[bins.b + 2u * stride], 1u);
            }
        }
    }
    workgroupBarrier();
    for (var i = lane; i < 256u * controls.channels; i += 256u) {
        let count = atomicLoad(&tile[i]);
        if count != 0u { atomicAdd(&tables.counts[i], count); }
    }
}

var<workgroup> prefix: array<u32, 256>;
var<workgroup> minimum: u32;

@compute @workgroup_size(256)
fn equalize_cdf(@builtin(workgroup_id) group: vec3u,
                @builtin(local_invocation_index) lane: u32) {
    let index = group.x * 256u + lane;
    let count = atomicLoad(&tables.counts[index]);
    prefix[lane] = count;
    workgroupBarrier();
    // Inclusive scan. The first populated bin is the only nonzero count
    // equal to its own prefix, and therefore the only writer of minimum.
    for (var stride = 1u; stride < 256u; stride *= 2u) {
        var addend = 0u;
        if lane >= stride { addend = prefix[lane - stride]; }
        workgroupBarrier();
        prefix[lane] += addend;
        workgroupBarrier();
    }
    let cdf = prefix[lane];
    if count != 0u && count == cdf { minimum = count; }
    workgroupBarrier();
    let total = prefix[255];
    if total <= minimum {
        // Preserve sub-bin detail when this channel has no dynamic range.
        tables.lut[index] = -1.;
    } else {
        tables.lut[index] = f32(max(cdf, minimum) - minimum) / f32(total - minimum);
    }
}

fn mapped(rgb: vec3f) -> vec3f {
    let bins = levels(rgb);
    if controls.mode == BRIGHTNESS {
        let level = brightness(bins);
        let tone = tables.lut[brightness_bin(level)];
        if tone < 0. { return rgb; }
        let luma = clamp(level / 255., 0., 1.);
        if luma == 0. { return vec3f(tone); }
        return rgb * (tone / luma);
    }
    let stride = select(0u, 256u, controls.mode == INDEPENDENT);
    let colour = vec3f(tables.lut[bins.r], tables.lut[bins.g + stride],
                       tables.lut[bins.b + 2u * stride]);
    return select(colour, rgb, colour < vec3f(0.));
}

@compute @workgroup_size(16, 16)
fn remap(@builtin(global_invocation_id) id: vec3u) {
    let p = id.xy;
    if any(p >= textureDimensions(image)) { return; }
    let original = textureLoad(image, p, 0);
    if !(original.a > 0.) || controls.blend == 0. {
        textureStore(output_image, p, original);
        return;
    }
    var colour = mapped(original.rgb);
    if controls.blend != 1. {
        colour = original.rgb + (colour - original.rgb) * controls.blend;
    }
    textureStore(output_image, p, vec4f(clamp(colour, vec3f(0.), vec3f(1.)), original.a));
}
