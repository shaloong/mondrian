struct Controls {
    step_origin: vec4<f32>,
    tolerance: f32,
    automatic: u32,
    repair_mask: u32,
    tile_columns: u32,
}

struct Patch {
    geometry: vec4<f32>,
    feather: f32,
    shape: u32,
    mode: u32,
    grid_falloff: f32,
    donors: vec4<i32>,
}

@group(0) @binding(0) var original: texture_2d<f32>;
@group(0) @binding(1) var<uniform> controls: Controls;
@group(0) @binding(2) var<storage, read> patches: array<Patch>;
@group(0) @binding(3) var<storage, read> ranges: array<vec2<u32>>;
@group(0) @binding(4) var<storage, read> indices: array<u32>;

override tile_edge: u32 = 32u;

fn finite(value: f32) -> bool {
    return (bitcast<u32>(value) & 0x7f800000u) != 0x7f800000u;
}

fn covered(value: vec4<f32>) -> bool {
    return finite(value.a) && value.a > 1.0e-6;
}

fn load_visible(coordinate: vec2<i32>, extent: vec2<i32>) -> vec4<f32> {
    if any(coordinate < vec2<i32>(0)) || any(coordinate >= extent) {
        return vec4<f32>(0.0);
    }
    return textureLoad(original, coordinate, 0);
}

fn auto_repair(coordinate: vec2<i32>, extent: vec2<i32>, center: vec4<f32>) -> vec4<f32> {
    let first = max(coordinate - vec2<i32>(1), vec2<i32>(0));
    let last = min(coordinate + vec2<i32>(1), extent - vec2<i32>(1));
    var ring: array<vec4<f32>, 8>;
    var ring_count = 0u;
    for (var y = first.y; y <= last.y; y += 1) {
        for (var x = first.x; x <= last.x; x += 1) {
            if all(vec2<i32>(x, y) == coordinate) {
                continue;
            }
            let neighbor = textureLoad(original, vec2<i32>(x, y), 0);
            if covered(neighbor) {
                ring[ring_count] = neighbor;
                ring_count += 1u;
            }
        }
    }
    var repaired = center;
    for (var channel = 0u; channel < 3u; channel += 1u) {
        let value = center[channel];
        if !finite(value) {
            continue;
        }
        var count = 0u;
        var low = 3.402823466e38;
        var high = -3.402823466e38;
        var samples: array<f32, 8>;
        for (var i = 0u; i < ring_count; i += 1u) {
            let texel = ring[i][channel];
            if finite(texel) {
                samples[count] = texel;
                count += 1u;
                low = min(low, texel);
                high = max(high, texel);
            }
        }
        let gap = max(low - value, value - high);
        if count < 3u || gap <= 0.0 {
            continue;
        }
        for (var i = 1u; i < count; i += 1u) {
            let texel = samples[i];
            var j = i;
            while j > 0u {
                let previous = samples[j - 1u];
                if previous <= texel {
                    break;
                }
                samples[j] = previous;
                j -= 1u;
            }
            samples[j] = texel;
        }
        let median = samples[(count - 1u) / 2u] * 0.5 + samples[count / 2u] * 0.5;
        if gap > controls.tolerance * max(abs(median), 1.0) {
            repaired[channel] = median;
        }
    }
    return repaired;
}

fn patch_weight(item: Patch, position: vec2<f32>) -> f32 {
    let distance = (position - item.geometry.xy) * item.geometry.zw;
    var radius = sqrt(distance.x * distance.x + distance.y * distance.y);
    if item.shape == 1u {
        radius = max(abs(distance.x), abs(distance.y));
    }
    if radius > 1.0 {
        return 0.0;
    }
    if item.feather == 0.0 {
        return 1.0;
    }
    return clamp((1.0 - radius) / item.feather, 0.0, 1.0);
}

fn patch_fill(item: Patch, coordinate: vec2<i32>, extent: vec2<i32>) -> vec4<f32> {
    if item.mode == 1u {
        return load_visible(coordinate + item.donors.xy, extent);
    }
    let x = coordinate.x;
    let y = coordinate.y;
    let positions = array<vec2<i32>, 4>(
        vec2<i32>(item.donors.x, y),
        vec2<i32>(item.donors.y, y),
        vec2<i32>(x, item.donors.z),
        vec2<i32>(x, item.donors.w),
    );
    let distance = abs(vec4<f32>(f32(x), f32(x), f32(y), f32(y)) - vec4<f32>(item.donors))
        * controls.step_origin.xxyy;
    var total = 0.0;
    var result = vec3<f32>(0.0);
    for (var i = 0u; i < 4u; i += 1u) {
        let donor = load_visible(positions[i], extent);
        if covered(donor) {
            var weight = 1.0 / max(distance[i], 1.0e-6);
            if item.grid_falloff != 1.0 {
                weight = pow(weight, item.grid_falloff);
            }
            total += weight;
            let fraction = weight / total;
            result = result * (1.0 - fraction) + donor.rgb * fraction;
        }
    }
    return vec4<f32>(result, select(0.0, 1.0, total > 0.0));
}

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
    let points = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(points[vertex], 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let coordinate = vec2<i32>(floor(position.xy));
    let extent = vec2<i32>(textureDimensions(original));
    let center = textureLoad(original, coordinate, 0);
    var repaired = center;
    var amount = 0.0;
    if covered(center) {
        if controls.automatic != 0u {
            repaired = auto_repair(coordinate, extent, center);
            amount = select(0.0, 1.0, any(repaired.rgb != center.rgb));
        }
        if controls.tile_columns != 0u {
            let tile = vec2<u32>(coordinate) / tile_edge;
            let range = ranges[tile.y * controls.tile_columns + tile.x];
            let physical = ((vec2<f32>(coordinate) + vec2<f32>(0.5)) + controls.step_origin.zw)
                * controls.step_origin.xy;
            for (var i = range.x; i < range.y; i += 1u) {
                let item = patches[indices[i]];
                let weight = patch_weight(item, physical);
                if weight <= 0.0 {
                    continue;
                }
                let donor = patch_fill(item, coordinate, extent);
                if covered(donor) {
                    repaired = vec4<f32>(repaired.rgb * (1.0 - weight) + donor.rgb * weight, center.a);
                    amount = max(amount, weight);
                }
            }
        }
    }
    if controls.repair_mask != 0u {
        return vec4<f32>(vec3<f32>(amount), center.a);
    }
    return repaired;
}
