// Dense HWC tensors, four adjacent output channels per invocation.
// FacePlan owns all offsets and tensor lifetimes. Offsets are in scalar f32s.
struct Layer {
    kind: u32,
    width: u32,
    height: u32,
    channels: u32,
    src: u32,
    dst: u32,
    inputs: u32,
    coefficients: u32,
    skip_src: u32,
    relu: u32,
    fit_width: u32,
    fit_height: u32,
}
@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var<uniform> layer: Layer;
@group(0) @binding(2) var<storage, read> weights: array<vec4f>;
@group(0) @binding(3) var<storage, read_write> tensors: array<vec4f>;
@group(0) @binding(4) var<storage, read_write> faces: array<vec4u, 8>;

fn encode(v: vec3f, row: vec4f) -> f32 {
    let pixel = rounded(v.x * row.x) + rounded(v.y * row.y) + rounded(v.z * row.z);
    let x = clamp(pixel, 0., 1.);
    let srgb = select(rounded(1.055 * pow(x, 1. / 2.4)) - 0.055, 12.92 * x, x <= 0.0031308);
    return floor(rounded(255. * srgb) + 0.5);
}

fn sample_bgr(p: vec2u) -> vec4f {
    let fit = vec2u(layer.fit_width, layer.fit_height);
    if any(p >= fit) { return vec4f(0.); }
    let address = ((2u * p + vec2u(1)) * textureDimensions(picture)) / (2u * fit);
    let texel = textureLoad(picture, address, 0);
    let exponent = vec4u(0x7f800000u);
    if texel.a <= 0. || any((bitcast<vec4u>(texel) & exponent) == exponent) {
        return vec4f(0.);
    }
    let base = layer.coefficients / 4u;
    return vec4f(encode(texel.rgb, weights[base]), encode(texel.rgb, weights[base+1u]),
                 encode(texel.rgb, weights[base+2u]), 0.);
}

// Preserve the scalar backend's channel order and f32 rounding. The first
// convolution uses a padded fourth channel and the same row layout.
fn accumulate(acc: vec4f, x: vec4f, weight: u32, pitch: u32) -> vec4f {
    return acc + rounded4(x.x * weights[weight])
               + rounded4(x.y * weights[weight + pitch])
               + rounded4(x.z * weights[weight + 2u * pitch])
               + rounded4(x.w * weights[weight + 3u * pitch]);
}

fn pointwise(p: u32, lane: u32, count: u32) -> vec4f {
    let bias = layer.coefficients / 4u + lane;
    let src = layer.src / 4u + p * (layer.inputs / 4u);
    var acc = weights[bias];
    for (var i = 0u; i < layer.inputs; i += 4u) {
        acc = accumulate(acc, tensors[src + i / 4u], bias + (1u + i) * count, count);
    }
    return acc;
}

fn convolution(p: vec2u, lane: u32, count: u32) -> vec4f {
    let bias = layer.coefficients / 4u + lane;
    let stem = layer.kind == 1u;
    let stride = select(1u, 2u, stem);
    let size = stride * vec2u(layer.width, layer.height);
    var acc = weights[bias];
    for (var ky = 0u; ky < 3u; ky++) {
        for (var kx = 0u; kx < 3u; kx++) {
            let xy = stride * p + vec2u(kx, ky) - vec2u(1);
            if any(xy >= size) { continue; }
            let at = xy.y * size.x + xy.x;
            let tap = ky * 3u + kx;
            if stem {
                let rgb = tensors[layer.src / 4u + at];
                acc = accumulate(acc, rgb, bias + (1u + tap * 4u) * count, count);
            } else {
                let v = tensors[layer.src / 4u + at * count + lane];
                acc += rounded4(v * weights[bias + (1u + tap) * count]);
            }
        }
    }
    return acc;
}

fn pool(p: vec2u, lane: u32, count: u32) -> vec4f {
    let pitch = 2u * layer.width * count;
    let tl = layer.src / 4u + 2u * (p.y * pitch + p.x * count) + lane;
    return max(max(tensors[tl], tensors[tl + count]),
               max(tensors[tl + pitch], tensors[tl + pitch + count]));
}

@compute @workgroup_size(8, 8)
fn infer(@builtin(global_invocation_id) id: vec3u) {
    let count = layer.channels / 4u;
    let pitch = layer.width * count;
    if id.x >= pitch || id.y >= layer.height { return; }
    let p = vec2u(id.x / count, id.y);
    let lane = id.x % count;
    let at = id.y * pitch + id.x;
    var result: vec4f;
    switch layer.kind {
        case 0u: { result = sample_bgr(p); }
        case 1u, 3u: { result = convolution(p, lane, count); }
        case 2u: { result = pointwise(p.y * layer.width + p.x, lane, count); }
        case 4u: { result = pool(p, lane, count); }
        case 5u: {
            let up = ((p.y / 2u) * (layer.width / 2u) + p.x / 2u) * count + lane;
            result = tensors[layer.src / 4u + at] + tensors[layer.skip_src / 4u + up];
        }
        default: { return; }
    }
    tensors[layer.dst / 4u + at] = select(result, max(result, vec4f(0.)), layer.relu != 0u);
}

// At most 32² + 16² + 8² anchors. Quantized order is score descending,
// then smaller stride and earlier row-major index. Store x1-1 and y1-1
// so that a right or bottom edge of 256 fits in a byte.
var<workgroup> candidates: array<vec2u, 1344>;
var<workgroup> best: atomic<u32>;

fn proposal(index: u32, count8: u32, count16: u32) -> vec2u {
    let large = index >= count8 + count16;
    let middle = index >= count8;
    let stride = select(select(8u, 16u, middle), 32u, large);
    let offset = select(select(layer.src, layer.skip_src, middle), layer.dst, large);
    let at = index - select(select(0u, count8, middle), count8 + count16, large);
    let width = layer.width / stride;
    let base = offset / 4u + 2u * at;
    let v = tensors[base];
    let conf = 1. / (vec2f(1.) + exp(-v.xy));
    let score = u32(floor(1000. * sqrt(conf.x * conf.y) + 0.5));
    if score < 700u { return vec2u(0); }
    let center = (vec2f(vec2u(at % width, at / width)) + v.zw) * f32(stride);
    let radius = exp(tensors[base + 1u].xy) * (0.5 * f32(stride));
    let limits = vec2f(f32(layer.fit_width), f32(layer.fit_height));
    let lo = vec2u(clamp(floor(center - radius + vec2f(0.5)), vec2f(0.), limits));
    let hi = vec2u(clamp(floor(center + radius + vec2f(0.5)), vec2f(0.), limits));
    if any(hi < lo + vec2u(4)) { return vec2u(0); }
    let bounds = lo.x | (lo.y << 8u) | ((hi.x - 1u) << 16u) | ((hi.y - 1u) << 24u);
    return vec2u((score << 11u) | (2047u - index), bounds);
}

fn rectangle(bits: u32) -> vec4u {
    let parts = vec4u(bits, bits >> 8u, bits >> 16u, bits >> 24u);
    return (parts & vec4u(255)) + vec4u(0, 0, 1, 1);
}

fn area(box: vec4u) -> u32 {
    let span = box.zw - min(box.xy, box.zw);
    return span.x * span.y;
}

fn suppress(a: vec4u, b: vec4u) -> bool {
    let intersection = area(vec4u(max(a.xy, b.xy), min(a.zw, b.zw)));
    return intersection * 10u > (area(a) + area(b) - intersection) * 3u;
}

@compute @workgroup_size(128)
fn decode(@builtin(local_invocation_index) lane: u32) {
    let pixels = layer.width * layer.height;
    let total = pixels / 64u + pixels / 256u + pixels / 1024u;
    for (var i = lane; i < total; i += 128u) {
        candidates[i] = proposal(i, pixels / 64u, pixels / 256u);
    }
    var previous = vec4u(0);
    for (var round_index = 0u; round_index < 8u; round_index++) {
        var top = 0u;
        for (var i = lane; i < total; i += 128u) {
            let item = candidates[i];
            if item.x == 0u { continue; }
            if round_index > 0u && suppress(rectangle(item.y), previous) {
                candidates[i].x = 0u;
            } else {
                top = max(top, item.x);
            }
        }
        atomicMax(&best, top);
        workgroupBarrier();
        let rank = atomicLoad(&best);
        if rank != 0u {
            previous = rectangle(candidates[2047u - (rank & 2047u)].y);
        }
        workgroupBarrier();
        if lane == 0u {
            let fit = vec2u(layer.fit_width, layer.fit_height);
            let scaled = (previous * textureDimensions(picture).xyxy + fit.xyxy / 2u) / fit.xyxy;
            faces[round_index] = select(vec4u(0), scaled, rank != 0u);
            atomicStore(&best, 0u);
        }
        workgroupBarrier();
    }
}
