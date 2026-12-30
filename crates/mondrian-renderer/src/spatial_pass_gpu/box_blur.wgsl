// A workgroup writes a span of up to 128 overlapping windows. Each
// contains the common interval [end-radius, start+radius], a suffix on
// its left and a prefix on its right. Windows at least 129 taps wide
// always have a common interval, even for a full workgroup.
struct Axis {
    length: u32,
    vertical: u32,
    radius: u32,
    repeat_edge: f32,
    fraction: f32,
    normalization: f32,
    coverage: u32,
    outer: f32,
}
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var destination: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> axis: Axis;

fn coord(p: i32, line: i32) -> vec2i {
    return select(vec2i(p, line), vec2i(line, p), axis.vertical != 0u);
}

fn sample_at(p: i32, line: i32) -> vec4f {
    let index = clamp(p, 0, i32(axis.length) - 1);
    let weight = select(1., axis.repeat_edge, p != index);
    let color = textureLoad(source, coord(index, line), 0);
    if (axis.coverage & 1u) != 0u {
        let alpha = clamp(color.a, 0., 1.);
        return vec4f(color.rgb * alpha, alpha) * weight;
    }
    return color * weight;
}

var<workgroup> interior: array<vec4f, 128>;
var<workgroup> suffix: array<vec4f, 256>;
var<workgroup> prefix: array<vec4f, 256>;

fn store_result(p: i32, line: i32, sum: vec4f) {
    var value = sum / axis.normalization;
    if (axis.coverage & 2u) != 0u {
        let alpha = clamp(value.a, 0., 1.);
        if alpha > 0. { value = vec4f(value.rgb / alpha, alpha); }
        else { value = vec4f(0.); }
    }
    textureStore(destination, coord(p, line), value);
}

// Every window covers the whole line. Reduce it only once, then account
// for repeated boundary pixels by multiplicity, including the outer pair.
fn whole_line(lane: u32, line: i32) {
    let limit = i32(axis.length) - 1;
    var sum = vec4f(0.);
    for (var i = i32(lane); i <= limit; i += 128) {
        sum += sample_at(i, line);
    }
    interior[lane] = sum;
    for (var width = 64u; width > 0u; width /= 2u) {
        workgroupBarrier();
        if lane < width { interior[lane] += interior[lane + width]; }
    }
    workgroupBarrier();
    let left = axis.repeat_edge * sample_at(0, line);
    let right = axis.repeat_edge * sample_at(limit, line);
    for (var p = i32(lane); p <= limit; p += 128) {
        var value = interior[0];
        if axis.repeat_edge != 0. {
            let radius = i32(axis.radius);
            value += left * (f32(radius - p) + axis.fraction + axis.outer);
            value += right * (f32(radius + p - limit) + axis.fraction + axis.outer);
        }
        store_result(p, line, value);
    }
}

@compute @workgroup_size(128)
fn blur(@builtin(workgroup_id) group: vec3u, @builtin(local_invocation_index) lane: u32) {
    let line = i32(group.y);
    if axis.radius >= axis.length - 1u {
        whole_line(lane, line);
        return;
    }
    let start = i32(group.x * 128u);
    let end = min(start + 127, i32(axis.length) - 1);
    let radius = i32(axis.radius);
    let p = start + i32(lane);
    let lo = end - radius;
    let hi = start + radius;
    let limit = i32(axis.length) - 1;
    var sum = vec4f(0.);
    for (var i = max(0, lo) + i32(lane); i <= min(hi, limit); i += 128) {
        sum += sample_at(i, line);
    }
    if axis.repeat_edge != 0. && lane == 0u {
        if lo < 0 { sum += f32(-lo) * axis.repeat_edge * sample_at(0, line); }
        if hi > limit { sum += f32(hi - limit) * axis.repeat_edge * sample_at(limit, line); }
    }
    interior[lane] = sum;
    suffix[lane] = vec4f(0.);
    prefix[lane] = vec4f(0.);
    if p < end { suffix[lane] = sample_at(p - radius, line); }
    if p > start && p <= end { prefix[lane] = sample_at(p + radius, line); }

    // Double buffer the scans, so each round needs just one barrier.
    var bank = 0u;
    for (var distance = 1u; distance < 128u; distance *= 2u) {
        workgroupBarrier();
        let slot = bank + lane;
        var left = suffix[slot];
        var right = prefix[slot];
        if lane + distance < 128u { left += suffix[slot + distance]; }
        if lane >= distance { right += prefix[slot - distance]; }
        bank = 128u - bank;
        suffix[bank + lane] = left;
        prefix[bank + lane] = right;
        let half_width = 64u / distance;
        if lane < half_width {
            interior[lane] += interior[lane + half_width];
        }
    }
    workgroupBarrier();
    if p > end { return; }
    sum = interior[0] + (suffix[bank + lane] + prefix[bank + lane]);
    if axis.fraction > 0. {
        sum += axis.fraction * (sample_at(p - radius - 1, line) + sample_at(p + radius + 1, line));
    }
    if axis.outer > 0. {
        sum += axis.outer * (sample_at(p - radius - 2, line) + sample_at(p + radius + 2, line));
    }
    store_result(p, line, sum);
}
