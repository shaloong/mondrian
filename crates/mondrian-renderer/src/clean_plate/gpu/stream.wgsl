struct Settings {
    destination_roi: vec4<u32>,
    source_roi: vec4<u32>,
    source_size: vec4<u32>,
    transform: vec4<f32>,
    edge: vec4<f32>,
    step: vec4<u32>,
}

@group(0) @binding(0) var<storage, read> source: array<vec4<f32>>;
// Tightly packed RGBA followed by one scalar count per pixel only when
// foreground rejection is active. Readback copies exactly the RGBA prefix.
@group(0) @binding(1) var<storage, read_write> plate: array<f32>;
@group(0) @binding(2) var<uniform> settings: Settings;

fn read_pixel(id: u32) -> vec4<f32> {
    let i = 4u * id;
    return vec4(plate[i], plate[i+1u], plate[i+2u], plate[i+3u]);
}

fn write_pixel(id: u32, pixel: vec4<f32>) {
    let i = 4u * id;
    plate[i] = pixel.r;
    plate[i+1u] = pixel.g;
    plate[i+2u] = pixel.b;
    plate[i+3u] = pixel.a;
}

fn associate(value: vec4<f32>) -> vec4<f32> {
    return vec4(value.rgb * value.a, value.a);
}

fn straight(value: vec4<f32>) -> vec4<f32> {
    if value.a <= 0.0 {
        return vec4(0.0);
    }
    let rgb = clamp(value.rgb / value.a, vec3(-3.402823466e38), vec3(3.402823466e38));
    return vec4(rgb, min(value.a, 1.0));
}

struct Tap {
    value: vec4<f32>,
    supported: bool,
}

fn texel(position: vec2<f32>, weight: f32) -> Tap {
    let clamped = clamp(position, vec2(0.0), vec2<f32>(settings.source_size.xy - vec2(1u)));
    let outside = abs(position - clamped) * settings.transform.zw;
    let edge = clamp(vec2(1.0) + (vec2(settings.edge.x) - outside) / settings.transform.zw,
        vec2(0.0), vec2(1.0));
    let effective_weight = weight * min(edge.x, edge.y);
    if effective_weight <= 0.0 {
        return Tap(vec4(0.0), false);
    }
    let local = vec2<u32>(clamped) - settings.source_roi.xy;
    if any(local >= settings.source_roi.zw) {
        return Tap(vec4(0.0), false);
    }
    let pixel = source[local.y * settings.source_roi.z + local.x];
    if pixel.a < 0.0 {
        return Tap(pixel, true);
    }
    return Tap(associate(pixel) * effective_weight, true);
}

fn reproject(id: u32) -> vec4<f32> {
    let unsupported = select(vec4(0.0), vec4(0.0, 0.0, 0.0, -1.0), settings.step.w != 0u);
    if settings.source_roi.z == 0u || settings.source_roi.w == 0u {
        return unsupported;
    }
    let width = settings.destination_roi.z;
    let target_texel = vec2<f32>(settings.destination_roi.xy + vec2(id % width, id / width));
    let point = target_texel + settings.transform.xy;
    let corner = floor(point);
    let phase = point - corner;
    var result = vec4(0.0);
    var supported = false;
    for (var row = 0u; row < 2u; row += 1u) {
        for (var col = 0u; col < 2u; col += 1u) {
            let weight = select(1.0 - phase.x, phase.x, col == 1u) *
                select(1.0 - phase.y, phase.y, row == 1u);
            if weight > 0.0 {
                let tap = texel(corner + vec2<f32>(f32(col), f32(row)), weight);
                if tap.value.a < 0.0 {
                    return tap.value;
                }
                supported = supported || tap.supported;
                result += tap.value;
            }
        }
    }
    return select(unsupported, straight(result), supported);
}

@compute @workgroup_size(32)
fn stream_band(@builtin(global_invocation_id) id: vec3<u32>) {
    let count = settings.step.x;
    let reference = settings.step.y;
    if id.x >= settings.destination_roi.z * settings.destination_roi.w ||
        count == 0u || count > 200u || reference >= count {
        return;
    }
    let current = reproject(id.x);
    if count == 1u {
        write_pixel(id.x, current);
        return;
    }
    if settings.step.w != 0u {
        let counter = 4u * settings.destination_roi.z * settings.destination_roi.w + id.x;
        var visible = 0.0;
        var sum = vec4(0.0);
        if reference > 0u {
            visible = plate[counter];
            sum = read_pixel(id.x);
        }
        if current.a >= 0.0 {
            visible += 1.0;
            let associated = associate(current);
            if visible == 1.0 {
                sum = associated;
            } else if settings.step.z == 1u {
                let weight = 1.0 / visible;
                sum = sum * (1.0 - weight) + associated * weight;
            } else {
                sum = max(sum, associated);
            }
        }
        plate[counter] = visible;
        if reference + 1u == count {
            sum = select(vec4(0.0, 0.0, 0.0, -1.0), straight(sum), visible > 0.0);
        }
        write_pixel(id.x, sum);
        return;
    }
    var value = associate(current);
    if settings.step.z == 1u {
        value *= 1.0 / f32(count);
        if reference != 0u {
            value = read_pixel(id.x) + value;
        }
    } else if reference != 0u {
        value = max(read_pixel(id.x), value);
    }
    if reference + 1u == count {
        value = straight(value);
    }
    write_pixel(id.x, value);
}
