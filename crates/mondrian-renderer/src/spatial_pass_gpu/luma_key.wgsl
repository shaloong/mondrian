// Evaluate the actual input window. A 16 x 16 workgroup plus at most
// six pixels of halo on each side fits in 28 shared 32-bit row masks.
struct Controls {
    // semantic key type, halo, apply to source, invert before application
    options: vec4u,
    // threshold, tolerance, signed thinning radius, padding
    levels: vec4f,
}
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var output: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> controls: Controls;
var<workgroup> rows: array<atomic<u32>,28>;

// Compare rounded binary32 code values. Exposing each product's bits
// prevents a multiply-add contraction from changing a threshold decision.
fn rounded(value: f32) -> f32 {
    let bits = bitcast<u32>(value);
    return bitcast<f32>(select(bits, 0u, (bits & 0x7fffffffu) == 0u));
}

fn keep(p: vec4f) -> bool {
    if p.a <= 0.0 { return false; }
    let r = rounded(0.2126 * p.r);
    let g = rounded(0.7152 * p.g);
    let b = rounded(0.0722 * p.b);
    let y = rounded(rounded(r + g) + b);
    let level = rounded(clamp(y, 0.0, 1.0) * 255.0);
    let threshold = controls.levels.x;
    let tolerance = controls.levels.y;
    switch controls.options.x {
        case 1u: { return level <= threshold; }
        case 2u: { return level >= threshold; }
        case 3u: { return abs(level - threshold) > tolerance; }
        default: { return abs(level - threshold) <= tolerance; }
    }
}

fn write_selection(pos: vec2u, source: vec4f, coverage: f32) {
    var result = vec4f(0.0, 0.0, 0.0, coverage);
    if controls.options.z != 0u {
        let matte = select(coverage, 1.0 - coverage, controls.options.w != 0u);
        result = vec4f(source.rgb, clamp(source.a, 0.0, 1.0) * matte);
    }
    textureStore(output, pos, result);
}

fn distance_coverage(local: vec2u, radius: u32, thin: f32) -> f32 {
    let centre = local + vec2u(radius);
    let dilation = thin < 0.0;
    if (atomicLoad(&rows[centre.y]) & (1u << centre.x)) != 0u {
        return select(0.0, 1.0, dilation);
    }
    let mask = (1u << (2u * radius + 1u)) - 1u;
    var best = 36u;
    for (var row = local.y; row <= centre.y + radius; row++) {
        let bits = (atomicLoad(&rows[row]) >> local.x) & mask;
        if bits != 0u {
            let left = bits & ((1u << radius) - 1u);
            let right = bits >> radius;
            let dl = select(32u, radius - firstLeadingBit(left), left != 0u);
            let dr = select(32u, firstTrailingBit(right), right != 0u);
            let dx = min(dl, dr);
            let dy = u32(abs(i32(row) - i32(centre.y)));
            best = min(best, dx * dx + dy * dy);
            if best == 1u { break; }
        }
    }
    let distance = sqrt(f32(best));
    return clamp(select(distance - thin, 1.0 - distance - thin, dilation), 0.0, 1.0);
}

@compute @workgroup_size(16,16)
fn luma_key(
    @builtin(global_invocation_id) id: vec3u,
    @builtin(local_invocation_id) local: vec3u,
    @builtin(local_invocation_index) lane: u32,
) {
    let extent = textureDimensions(image);
    let radius = controls.options.y;
    if radius == 0u {
        if all(id.xy < extent) {
            let p = textureLoad(image, id.xy, 0);
            write_selection(id.xy, p, select(0.0, 1.0, keep(p)));
        }
        return;
    }
    // Only the opposite class can affect a nonsaturated sample. Never
    // synthesize bits for missing neighbours beyond the true image edge.
    let origin = vec2i(id.xy - local.xy) - vec2i(i32(radius));
    let width = 16u + 2u * radius;
    for (var index = lane; index < width * width; index += 256u) {
        let x = index % width;
        let y = index / width;
        let pos = origin + vec2i(i32(x), i32(y));
        if all(pos >= vec2i(0)) && all(pos < vec2i(extent)) {
            if keep(textureLoad(image, pos, 0)) == (controls.levels.z < 0.0) {
                atomicOr(&rows[y], 1u << x);
            }
        }
    }
    workgroupBarrier();
    if all(id.xy < extent) {
        let coverage = distance_coverage(local.xy, radius, controls.levels.z);
        var source = vec4f(0.0);
        if controls.options.z != 0u { source = textureLoad(image, id.xy, 0); }
        write_selection(id.xy, source, coverage);
    }
}
