struct Settings {
    // Physical sample step X/Y, then the stage origin in raster-index units.
    grid: vec4<f32>,
    // Number of tile columns, number of strokes, tile edge, reserved.
    limits: vec4<u32>,
}

struct Stroke {
    ink: vec4<f32>,
    tip: vec4<f32>,
    options: vec4<u32>,
    offset: vec4<f32>,
}

struct Dab {
    positions: vec4<f32>,
    stroke: vec4<u32>,
}

struct StrokeAccumulation {
    remaining: f32,
    transported: vec4<f32>,
}

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var<uniform> settings: Settings;
@group(0) @binding(2) var<storage, read> strokes: array<Stroke>;
@group(0) @binding(3) var<storage, read> dabs: array<Dab>;
@group(0) @binding(4) var<storage, read> tiles: array<vec2<u32>>;
@group(0) @binding(5) var<storage, read> references: array<u32>;
@group(0) @binding(6) var<storage, read_write> smudge_output: array<vec4<f32>>;
@group(0) @binding(7) var<storage, read> smudge_pigment: array<vec4<f32>>;

fn associate(value: vec4<f32>) -> vec4<f32> {
    let a = clamp(value.a, 0.0, 1.0);
    if a == 0.0 {
        return vec4(0.0);
    }
    return vec4(value.rgb * a, a);
}

fn read_associated(coordinates: vec2<i32>, extent: vec2<i32>) -> vec4<f32> {
    if any(coordinates < vec2(0)) || any(coordinates >= extent) {
        return vec4(0.0);
    }
    return associate(textureLoad(source, coordinates, 0));
}

fn sample_associated(point: vec2<f32>) -> vec4<f32> {
    let size = vec2<i32>(textureDimensions(source));
    if any(point <= vec2(-1.0)) || any(point >= vec2<f32>(size)) {
        return vec4(0.0);
    }
    let floored = floor(point);
    let p = vec2<i32>(floored);
    let fraction = point - floored;
    let ul = read_associated(p, size);
    let ur = read_associated(p + vec2(1, 0), size);
    let bl = read_associated(p + vec2(0, 1), size);
    let br = read_associated(p + vec2(1, 1), size);
    let top = ul + (ur - ul) * fraction.x;
    let bottom = bl + (br - bl) * fraction.x;
    return top + (bottom - top) * fraction.y;
}

fn stamp_weight(distance: f32, tip: vec4<f32>) -> f32 {
    let radius = tip.x * 0.5;
    let shoulder = 0.5 * max(settings.grid.x, settings.grid.y);
    let outer = radius + shoulder;
    let inner = min(tip.y * radius, max(0.0, radius - shoulder));
    let u = clamp((distance - inner) / (outer - inner), 0.0, 1.0);
    return tip.w * (1.0 - u * u * (3.0 - 2.0 * u));
}

fn blend_color(base: vec4<f32>, ink: vec4<f32>, coverage: f32, mode: u32) -> vec4<f32> {
    let alpha = ink.a * coverage;
    if alpha <= 0.0 {
        return base;
    }
    let inverse = 1.0 - alpha;
    let src = ink.rgb * coverage;
    var rgb = src + base.rgb * inverse;
    switch mode {
        case 1u: { rgb = src + base.rgb; }
        case 2u: { rgb = src * (1.0 - base.a) + base.rgb * inverse + base.rgb * src; }
        case 3u: { rgb = src + base.rgb - base.rgb * src; }
        default: {}
    }
    return vec4(rgb, alpha + base.a * inverse);
}

fn apply_stroke(
    base: vec4<f32>,
    coordinates: vec2<f32>,
    stroke: Stroke,
    accumulated: StrokeAccumulation,
) -> vec4<f32> {
    let amount = 1.0 - accumulated.remaining;
    let coverage = amount * stroke.tip.z;
    if coverage <= 0.0 {
        return base;
    }
    let tool = stroke.options.x;
    let blend = stroke.options.y;
    switch tool {
        case 0u: { return blend_color(base, associate(stroke.ink), coverage, blend); }
        case 1u: {
            let sample_position = coordinates + stroke.offset.xy / settings.grid.xy;
            return blend_color(base, sample_associated(sample_position), coverage, blend);
        }
        case 2u: { return base * (1.0 - coverage); }
        default: { return blend_color(base, accumulated.transported / amount, coverage, blend); }
    }
}

@compute @workgroup_size(32)
fn pick_up_smudge(@builtin(global_invocation_id) invocation: vec3<u32>) {
    let index = invocation.x;
    if index >= settings.limits.y {
        return;
    }
    let stroke = strokes[index];
    if stroke.options.x != 3u || stroke.options.w == 0u {
        return;
    }
    let start = stroke.options.z;
    let end = start + stroke.options.w;
    let first = dabs[start].positions.zw / settings.grid.xy - settings.grid.zw - vec2(0.5);
    var pigment = sample_associated(first);
    for (var i = start; i < end; i++) {
        let previous = dabs[i].positions.zw / settings.grid.xy - settings.grid.zw - vec2(0.5);
        pigment += (sample_associated(previous) - pigment) * 0.25;
        smudge_output[i] = pigment;
    }
}

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let points = array(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(points[index], 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let coordinates = floor(position.xy);
    let original = textureLoad(source, vec2<i32>(coordinates), 0);
    let cell = vec2<u32>(coordinates) / settings.limits.z;
    let range = tiles[cell.y * settings.limits.x + cell.x];
    if range.x == range.y {
        return original;
    }
    let point = (coordinates + vec2(0.5) + settings.grid.zw) * settings.grid.xy;
    var base = associate(original);
    var ever_changed = false;
    var i = range.x;
    while i < range.y {
        let stroke_id = dabs[references[i]].stroke.x;
        let stroke = strokes[stroke_id];
        var a = StrokeAccumulation(1.0, vec4(0.0));
        while i < range.y {
            let index = references[i];
            let dab = dabs[index];
            if dab.stroke.x != stroke_id {
                break;
            }
            i += 1u;
            if a.remaining == 0.0 {
                continue;
            }
            let gap = point - dab.positions.xy;
            let weight = stamp_weight(length(gap), stroke.tip);
            if stroke.options.x == 3u {
                a.transported += smudge_pigment[index] * (a.remaining * weight);
            }
            a.remaining *= 1.0 - weight;
        }
        let next = apply_stroke(base, coordinates, stroke, a);
        ever_changed = ever_changed || any(next != base);
        base = next;
    }
    if !ever_changed {
        return original;
    }
    if base.a == 0.0 {
        return vec4(0.0);
    }
    return vec4(base.rgb / base.a, base.a);
}
