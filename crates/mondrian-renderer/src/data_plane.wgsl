// Non-color plane in a complete Float32 texture. Index products are
// validated by the recorder. Ties at a texel edge choose the higher index.
struct Controls {
    selection: vec4u,
    window: vec4u,
}

@group(0) @binding(0) var source_image: texture_2d<f32>;
@group(0) @binding(1) var output_image: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> params: Controls;
@group(0) @binding(3) var<storage, read_write> temporary: array<f32>;
@group(0) @binding(4) var data_image: texture_2d<f32>;

fn texel(p: vec2u) -> vec4f {
    let grid = textureDimensions(data_image);
    let src = (p * grid + grid / 2u) / textureDimensions(source_image);
    return textureLoad(data_image, src, 0);
}

// Move tiny magnitudes into the normal range before differencing them.
// Integer decomposition also handles adapters that flush denormals in ALU.
fn scaled_magnitude(bits: u32) -> f32 {
    if bits < 0x800000u {
        return f32(bits) * exp2(-85.);
    }
    return bitcast<f32>(bits + (64u << 23u));
}

fn depth_mask(z: u32) -> f32 {
    let cfg = params.selection;
    let negative = (cfg.y & 0x80000000u) != 0u;
    let magnitude = cfg.y & 0x7fffffffu;
    let invert = cfg.w != 0u;
    let near = !negative && z <= magnitude;
    if cfg.z == 0u {
        return select(0., 1., near != invert);
    }
    if z == magnitude && !negative { return 0.5; }
    var distance = bitcast<f32>(z);
    var center = bitcast<f32>(magnitude);
    var width = bitcast<f32>(cfg.z);
    let largest = max(max(z, magnitude), cfg.z);
    if largest < 0x10000000u {
        distance = scaled_magnitude(z);
        center = scaled_magnitude(magnitude);
        width = scaled_magnitude(cfg.z);
    } else if largest > 0x6f800000u {
        // Keep reciprocal estimates in the normal range even for MAX.
        distance *= exp2(-64.);
        center *= exp2(-64.);
        width *= exp2(-64.);
    }
    let d = abs(select(center, -center, negative) - distance);
    if d >= 0.5 * width {
        return select(0., 1., near != invert);
    }
    let t = 0.5 * divide(width - 2. * d, width);
    let tail = t * t * (3. - 2. * t);
    return select(tail, 1. - tail, near != invert);
}

fn id_valid(v: vec4f) -> bool {
    return v.w == 1. && all(v.xy >= vec2f(0.)) && all(v.xy <= vec2f(65535.))
        && all(v.xy == floor(v.xy))
        && (params.selection.x != 2u || (v.z >= 0. && v.z <= 1.));
}

fn id_mask(v: vec4f) -> f32 {
    if !id_valid(v) { return 0.; }
    let cfg = params.selection;
    let selected = v.x == f32(cfg.y) && v.y == 0.;
    let coverage = select(1., v.z, cfg.x == 2u);
    let value = select(0., coverage, selected);
    return select(value, 1. - value, cfg.w != 0u);
}

fn write_coverage(p: vec2u, coverage: f32) {
    let color = textureLoad(source_image, p, 0);
    textureStore(output_image, p, vec4f(color.rgb, clamp(color.a, 0., 1.) * coverage));
}

@compute @workgroup_size(8, 8)
fn direct(@builtin(global_invocation_id) id: vec3u) {
    if any(id.xy >= textureDimensions(source_image)) { return; }
    let v = texel(id.xy);
    var mask = 0.;
    if params.selection.x == 0u {
        let z = bitcast<u32>(v.x);
        let canonical = select(z, 0u, z == 0x80000000u);
        if v.w == 1. && canonical < 0x7f800000u && all(v.yz == vec2f(0.)) {
            mask = depth_mask(canonical);
        }
    } else {
        mask = id_mask(v);
    }
    write_coverage(id.xy, mask);
}

struct Window {
    sum: f32,
    residual: f32,
    positive: u32,
}

// A compensated running sum avoids drift on full-length lines. Keep a
// separate occupancy count to make an empty matte exactly transparent.
fn adjust(window: Window, v: f32, adding: bool) -> Window {
    let delta = select(-v, v, adding);
    let y = rounded(delta - window.residual);
    let sum = rounded(window.sum + y);
    let error = rounded(sum - window.sum) - y;
    let count = window.positive + select(0u, select(0xffffffffu, 1u, adding), v > 0.);
    if count == 0u { return Window(); }
    return Window(sum, error, count);
}

fn tap(second: bool, line: u32, i: u32) -> f32 {
    if second { return temporary[i * textureDimensions(source_image).x + line]; }
    return id_mask(texel(vec2u(i, line)));
}

// Each invocation advances one independent span. A span is at least as
// long as the radius, so restarting it costs at most two spans of work.
// Endpoints are truncated at the real image boundary, never a tile edge.
fn filter_span(second: bool, line: u32, block: u32) {
    let grid = textureDimensions(source_image);
    let size = select(grid.x, grid.y, second);
    let radius = params.window.x;
    let fraction = bitcast<f32>(params.window.y);
    let begin = block * params.window.z;
    if line >= select(grid.y, grid.x, second) || begin >= size { return; }
    let end = min(begin + params.window.z, size);
    let first = max(begin, radius) - radius;
    let last = min(begin + radius + 1u, size);
    var window = Window();
    for (var j = first; j < last; j++) {
        window = adjust(window, tap(second, line, j), true);
    }
    var before = 0.;
    if first != 0u { before = tap(second, line, first - 1u); }
    for (var i = begin; i < end; i++) {
        let next = i + radius + 1u;
        var after = 0.;
        if next < size { after = tap(second, line, next); }
        let whole = min(i, radius) + min(size - 1u - i, radius) + 1u;
        let fringe = select(0., 1., i > radius) + select(0., 1., next < size);
        let mass = f32(whole) + fraction * fringe;
        let value = clamp((window.sum + fraction * (before + after)) / mass, 0., 1.);
        if second {
            let p = vec2u(line, i);
            write_coverage(p, select(0., value, id_valid(texel(p))));
        } else {
            temporary[line * grid.x + i] = value;
        }
        if i >= radius {
            before = tap(second, line, i - radius);
            window = adjust(window, before, false);
        }
        window = adjust(window, after, true);
    }
}

@compute @workgroup_size(8, 8)
fn horizontal(@builtin(global_invocation_id) id: vec3u) {
    filter_span(false, id.y, id.x);
}

@compute @workgroup_size(8, 8)
fn vertical(@builtin(global_invocation_id) id: vec3u) {
    filter_span(true, id.x, id.y);
}
