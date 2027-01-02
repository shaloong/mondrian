// CPU authoring resolves the source placement for this raster.
const MAX_LENS_VALUE: f32 = 3.4028234663852886e38;
const LENS_FOUR_TAPS = array<vec2<i32>, 4>(
    vec2<i32>(0, 0), vec2<i32>(1, 0), vec2<i32>(0, 1), vec2<i32>(1, 1),
);

struct LensControls {
    highlight: vec4<f32>, // gain, threshold, saturation, linear
    luminance: vec4<f32>, // working luminance coefficients, depth slope or zero
    radius_map: vec4<f32>, // maximum radius, focus, inversion or half-band, map bound
    axes: vec4<f32>, // px/unit x/y, and the major axis direction
    footprint: vec4<f32>, // longest and shortest singular values, body/rim footprint
    map_x: vec4<f32>, // X row of the map affine, nearest flag
    map_y: vec4<f32>, // Y row of the map affine, focal-plane epsilon
    options: vec4<u32>, // map channel, repeat image, repeat map, tap count
}

struct LensTap {
    offset: vec2<f32>,
    weight: f32,
    rim: u32,
}

@group(0) @binding(0) var lens_source: texture_2d<f32>;
@group(0) @binding(1) var lens_emission: texture_2d<f32>;
@group(0) @binding(2) var lens_map: texture_2d<f32>;
@group(0) @binding(3) var<uniform> lens: LensControls;
@group(0) @binding(4) var<storage, read> lens_taps: array<LensTap>;

@vertex
fn vs_lens(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let xy = array<vec2<f32>, 3>(vec2<f32>(-1, -1), vec2<f32>(3, -1), vec2<f32>(-1, 3));
    return vec4<f32>(xy[index], 0.0, 1.0);
}

fn lens_encode(value: vec3<f32>) -> vec3<f32> {
    let x = abs(value);
    let result = select(
        1.055 * pow(x, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055),
        x * 12.92, x <= vec3<f32>(0.0031308),
    );
    return result * sign(value);
}

fn lens_decode(value: vec3<f32>) -> vec3<f32> {
    let x = abs(value);
    let result = select(
        min(pow((x + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4)), vec3<f32>(MAX_LENS_VALUE)),
        x / 12.92, x <= vec3<f32>(0.04045),
    );
    return result * sign(value);
}

fn lens_prepare(pixel: vec4<f32>) -> vec4<f32> {
    if (pixel.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    var rgb = pixel.rgb;
    if (lens.highlight.x > 0.0) {
        let positive = max(rgb, vec3<f32>(0.0));
        let peak = max(positive.r, max(positive.g, positive.b));
        if (peak > 0.0) {
            let scaled = positive / peak;
            let luma = max((scaled.r * lens.luminance.r + scaled.g * lens.luminance.g)
                + scaled.b * lens.luminance.b, 0.0);
            let value = min(peak * luma, MAX_LENS_VALUE);
            if (value > lens.highlight.y) {
                let relative = (1.0 - lens.highlight.y / value) * lens.highlight.x;
                let neutral = value * (relative * (1.0 - lens.highlight.z));
                let tint = relative * lens.highlight.z;
                rgb = clamp(rgb + (positive * tint + vec3<f32>(neutral)),
                    vec3<f32>(-MAX_LENS_VALUE), vec3<f32>(MAX_LENS_VALUE));
            }
        }
    }
    if (lens.highlight.w == 0.0) {
        rgb = lens_encode(rgb);
    }
    return vec4<f32>(rgb * pixel.a, pixel.a);
}

@fragment
fn fs_lens_prepare(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return lens_prepare(textureLoad(lens_source, vec2<i32>(floor(position.xy)), 0));
}

// Input is an isolated view of the preceding mip. Preserve the area of odd edges.
@fragment
fn fs_lens_reduce(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = floor(position.xy);
    let size = vec2<f32>(textureDimensions(lens_emission, 0));
    let step = size / max(floor(size * 0.5), vec2<f32>(1.0));
    let start = p * step;
    let end = (p + vec2<f32>(1.0)) * step;
    let first = vec2<i32>(floor(start));
    let last = min(vec2<i32>(ceil(end)), vec2<i32>(size));
    var sum = vec4<f32>(0.0);
    for (var y = first.y; y < last.y; y += 1) {
        let dy = min(end.y, f32(y) + 1.0) - max(start.y, f32(y));
        for (var x = first.x; x < last.x; x += 1) {
            let dx = min(end.x, f32(x) + 1.0) - max(start.x, f32(x));
            sum += ((dx / step.x) * (dy / step.y)) * textureLoad(lens_emission, vec2<i32>(x, y), 0);
        }
    }
    return clamp(sum, vec4<f32>(-MAX_LENS_VALUE), vec4<f32>(MAX_LENS_VALUE));
}

fn lens_level(source: texture_2d<f32>, uv: vec2<f32>, level: u32, repeat_edges: bool) -> vec4<f32> {
    let size = vec2<f32>(textureDimensions(source, level));
    return lens_level_at(source, uv * size, level, repeat_edges);
}

fn lens_level_at(source: texture_2d<f32>, center: vec2<f32>, level: u32, repeat_edges: bool) -> vec4<f32> {
    let size = vec2<i32>(textureDimensions(source, level));
    let unbounded = center - vec2<f32>(0.5);
    if (!repeat_edges && (any(unbounded <= vec2<f32>(-1.0)) || any(unbounded >= vec2<f32>(size)))) {
        return vec4<f32>(0.0);
    }
    let position = select(unbounded, clamp(unbounded, vec2<f32>(0.0),
        vec2<f32>(size) - vec2<f32>(1.0)), repeat_edges);
    let p = floor(position);
    let f = position - p;
    let cut = vec2<f32>(1.0) - f;
    let weights = vec4<f32>(cut.x * cut.y, f.x * cut.y, cut.x * f.y, f.x * f.y);
    var sum = vec4<f32>(0.0);
    for (var tap = 0u; tap < 4u; tap += 1u) {
        let index = vec2<i32>(p) + LENS_FOUR_TAPS[tap];
        if (repeat_edges) {
            sum += weights[tap] * textureLoad(source,
                clamp(index, vec2<i32>(0), size - vec2<i32>(1)), i32(level));
        } else if (all(index >= vec2<i32>(0)) && all(index < size)) {
            sum += weights[tap] * textureLoad(source, index, i32(level));
        }
    }
    return clamp(sum, vec4<f32>(-MAX_LENS_VALUE), vec4<f32>(MAX_LENS_VALUE));
}

fn lens_at(uv: vec2<f32>, lod: f32) -> vec4<f32> {
    let level = clamp(lod, 0.0, f32(textureNumLevels(lens_emission) - 1u));
    let lower = u32(floor(level));
    let amount = level - f32(lower);
    let repeat_edges = lens.options.y == 1u;
    let base = lens_level(lens_emission, uv, lower, repeat_edges);
    if (amount == 0.0) {
        return base;
    }
    let next = lens_level(lens_emission, uv, lower + 1u, repeat_edges);
    return base * (1.0 - amount) + next * amount;
}

fn lens_nearest_map(uv: vec2<f32>, repeat_edges: bool) -> vec4<f32> {
    let size = vec2<i32>(textureDimensions(lens_map));
    let index = vec2<i32>(floor(uv * vec2<f32>(size)));
    if (repeat_edges) {
        return textureLoad(lens_map, clamp(index, vec2<i32>(0), size - vec2<i32>(1)), 0);
    }
    if (all(index >= vec2<i32>(0)) && all(index < size)) {
        return textureLoad(lens_map, index, 0);
    }
    return vec4<f32>(0.0);
}

// Keep nearest-cell and sharp-band decisions on the same side of
// representable boundaries as the scalar evaluation, including exact ties.
fn depth_dot(a: vec3<f32>, b: vec3<f32>) -> f32 {
    let xy = round32(round32(a.x * b.x) + round32(a.y * b.y));
    return round32(xy + round32(a.z * b.z));
}

fn depth_band_radius(value: f32) -> f32 {
    let outside = abs(value - lens.radius_map.y) - lens.radius_map.z;
    if (outside <= lens.map_y.w) { return 0.0; }
    if (outside >= 1.0 && lens.luminance.w >= 1.0) { return lens.radius_map.x; }
    return lens.radius_map.x * min(1.0, outside * lens.luminance.w);
}

fn lens_radius(local_center: vec2<f32>) -> f32 {
    if (lens.radius_map.w == 0.0) {
        return lens.radius_map.x;
    }
    // SOURCE_Z_CHANNEL is independent of image placement and normalization.
    if (lens.options.x == 5u) {
        let z = native_camera_depth(lens_map, vec2u(local_center), textureDimensions(lens_source));
        if (z < 0.) { return 0.; }
        return depth_band_radius(z);
    }
    let p = vec3<f32>(local_center, 1.0);
    var uv = vec2<f32>(dot(lens.map_x.xyz, p), dot(lens.map_y.xyz, p));
    if (lens.luminance.w > 0.0) {
        uv = vec2<f32>(depth_dot(lens.map_x.xyz, p), depth_dot(lens.map_y.xyz, p));
    }
    var rgba: vec4<f32>;
    if (lens.map_x.w != 0.0) {
        rgba = lens_nearest_map(uv, lens.options.z == 1u);
    } else {
        rgba = lens_level(lens_map, uv, 0u, lens.options.z == 1u);
    }
    let channel = lens.options.x;
    var value = clamp(select(dot(rgba.rgb, lens.luminance.rgb), rgba[min(channel - 1u, 3u)],
        channel != 0u), 0.0, 1.0);
    if (lens.luminance.w > 0.0 && channel == 0u) {
        value = clamp(depth_dot(rgba.rgb, lens.luminance.rgb), 0.0, 1.0);
    }
    // A positive slope selects an explicit depth band. Legacy lens
    // packets keep luminance.w at zero, with radius_map.z as the invert flag.
    if (lens.luminance.w > 0.0) {
        return depth_band_radius(value);
    }
    let mapped = select(value, 1.0 - value, lens.radius_map.z != 0.0);
    let distance = abs(mapped - lens.radius_map.y);
    return select(lens.radius_map.x * distance, 0.0, distance <= lens.map_y.w);
}

fn lens_finish(associated: vec4<f32>) -> vec4<f32> {
    if (associated.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    var rgb = clamp(associated.rgb / associated.a, vec3<f32>(-MAX_LENS_VALUE),
        vec3<f32>(MAX_LENS_VALUE));
    if (lens.highlight.w == 0.0) {
        rgb = lens_decode(rgb);
    }
    return vec4<f32>(rgb, min(associated.a, 1.0));
}

@fragment
fn fs_lens_blur(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let center = floor(position.xy) + vec2<f32>(0.5);
    let radius = lens_radius(center);
    if (radius == 0.0 || lens.options.w == 0u) {
        return textureLoad(lens_source, vec2<i32>(floor(center)), 0);
    }
    let extent = vec2<f32>(textureDimensions(lens_source, 0));
    let degrees = vec2<f32>(radius) * lens.footprint.zw;
    let minor = max(vec2<f32>(1.0), degrees * lens.footprint.y);
    let major = max(minor, degrees * lens.footprint.x);
    let limit = max(1u, min(192u / lens.options.w, 7u));
    // A reciprocal estimate can turn an isotropic footprint into two
    // distinct taps. Round the quotient before the discontinuous ceil.
    let ratio = vec2f(divide(major.x, minor.x), divide(major.y, minor.y));
    let subdivisions = vec2<u32>(clamp(ceil(ratio), vec2<f32>(1.0),
        vec2<f32>(f32(limit))));
    let lod = log2(max(minor, major / vec2<f32>(subdivisions)));
    var sum = vec4<f32>(0.0);
    for (var tap = 0u; tap < lens.options.w; tap += 1u) {
        let sample = lens_taps[tap];
        let count = subdivisions[sample.rim];
        let origin = center - radius * sample.offset * lens.axes.xy;
        let weight = sample.weight / f32(count);
        for (var sub = 0u; sub < count; sub += 1u) {
            let shift = ((f32(sub) + 0.5) / f32(count) - 0.5) * major[sample.rim];
            let point = origin + shift * lens.axes.zw;
            if (lens.luminance.w > 0.0 && lens.footprint.y == 0.0) {
                sum += weight * lens_level_at(lens_emission, point, 0u, true);
            } else {
                sum += weight * lens_at(point / extent, lod[sample.rim]);
            }
        }
    }
    return lens_finish(sum);
}
