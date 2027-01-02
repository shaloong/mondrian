struct Reduction {
    pixels: u32,
    references: u32,
    padding: vec2<u32>,
}

@group(0) @binding(0) var<storage, read> samples: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> plate: array<vec4<f32>>;
@group(0) @binding(2) var<uniform> settings: Reduction;

// Partition the active range around one pivot until it contains the midpoint.
// Equal samples stay together, which keeps a flat background linear in count.
fn select_middle(values: ptr<function, array<f32, 200>>, count: u32) -> f32 {
    let midpoint = count / 2u;
    var start = 0u;
    var stop = count;
    var center = 0.0;
    loop {
        let pivot = (*values)[start + (stop - start) / 2u];
        var low = start;
        var high = stop;
        var index = start;
        while index < high {
            let value = (*values)[index];
            if value < pivot {
                (*values)[index] = (*values)[low];
                (*values)[low] = value;
                low += 1u;
                index += 1u;
            } else if value > pivot {
                high -= 1u;
                (*values)[index] = (*values)[high];
                (*values)[high] = value;
            } else {
                index += 1u;
            }
        }
        if midpoint < low {
            stop = low;
        } else if midpoint >= high {
            start = high;
        } else {
            center = pivot;
            break;
        }
    }
    if count % 2u != 0u {
        return center;
    }
    var left = (*values)[0];
    for (var index = 1u; index < midpoint; index += 1u) {
        left = max(left, (*values)[index]);
    }
    return left * 0.5 + center * 0.5;
}

@compute @workgroup_size(32)
fn reduce_band(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= settings.pixels || settings.references == 0u || settings.references > 200u {
        return;
    }
    var values: array<f32, 200>;
    var result = vec4(0.0);
    for (var channel = 0u; channel < 4u; channel += 1u) {
        var visible = 0u;
        for (var reference = 0u; reference < settings.references; reference += 1u) {
            let sample = samples[reference * settings.pixels + id.x];
            if sample.a < 0.0 {
                continue;
            }
            let associated = vec4(sample.rgb * sample.a, sample.a);
            values[visible] = associated[channel];
            visible += 1u;
        }
        if visible == 0u {
            plate[id.x] = vec4(0.0, 0.0, 0.0, -1.0);
            return;
        }
        result[channel] = select_middle(&values, visible);
    }
    if result.a <= 0.0 {
        plate[id.x] = vec4(0.0);
        return;
    }
    let rgb = clamp(result.rgb / result.a, vec3(-3.402823466e38), vec3(3.402823466e38));
    plate[id.x] = vec4(rgb, min(result.a, 1.0));
}
