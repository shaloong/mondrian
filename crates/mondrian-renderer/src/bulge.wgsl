// See bulge/profile.rs. Each axis supplies (delta, squared normalized
// distance) at the two subpixel positions. Single sampling uses lane zero.
struct Bulge {
    centre: vec2<f32>,
    count: u32,
    pinned: u32,
    curve: array<u32, 32769>,
    rim: array<u32, 12289>,
    axes: array<vec2<f32>>,
}

@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> bulge: Bulge;

fn interpolate_curve(a: u32, b: u32, x: f32) -> u32 {
    let step = multiply_high(max(a, b) - min(a, b), u32(fract(x) * 4294967296.));
    return select(a - step, a + step, b >= a);
}

// Factor squared distance into m * 4^k with m in [1,4). Exponent
// adjustment is exact even for a pin far outside the image.
fn rim_scale(t: f32) -> f32 {
    let bits = bitcast<i32>(t);
    let k = ((bits >> 23u) - 127) >> 1u;
    let m = bitcast<f32>(bits - k * 16777216);
    let scale = bitcast<f32>((127 - k) << 23u);
    let x = (m - 1.) * 4096.;
    let i = u32(x);
    let value = interpolate_curve(bulge.rim[i], bulge.rim[i + 1u], x);
    return (f32(value) / 1073741824.) * scale;
}

fn inverse_scale(t: f32) -> f32 {
    if t >= 1. { return rim_scale(t); }
    let x = t * 32768.;
    let i = u32(x);
    let value = f32(interpolate_curve(bulge.curve[i], bulge.curve[i + 1u], x)) / 134217728.;
    if bulge.pinned != 0u && t > 0.00390625 {
        return min(value, rim_scale(t));
    }
    return value;
}

fn associated(p: vec2<i32>) -> vec4<f32> {
    let pixel = textureLoad(image, p, 0);
    let a = clamp(pixel.a, 0., 1.);
    return vec4(pixel.rgb * a, a);
}

fn bilinear(offset: vec2<f32>, limit: vec2<i32>) -> vec4<f32> {
    // Signed Q24 fractions carry into the integer part. Split before
    // adding so large centres need neither shader i64 nor f64 support.
    let unit = 16777216.;
    let origin = trunc(bulge.centre);
    let delta = trunc(offset);
    let fraction = vec2<i32>((bulge.centre - origin) * unit) + vec2<i32>((offset - delta) * unit);
    let base = origin + delta + vec2<f32>(fraction >> vec2(24u));
    let p = vec2<i32>(clamp(base, vec2(0.), vec2<f32>(limit)));
    let q = min(p + vec2(1), limit);
    let inside = (base >= vec2(0.)) & (base < vec2<f32>(limit));
    let f = select(vec2(0.), vec2<f32>(fraction & vec2(0xffffff)) / unit, inside);
    let top = associated(p) * (1.-f.x) + associated(vec2(q.x, p.y)) * f.x;
    let bottom = associated(vec2(p.x, q.y)) * (1.-f.x) + associated(q) * f.x;
    return top * (1.-f.y) + bottom * f.y;
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(position.xy);
    let size = textureDimensions(image);
    let limit = vec2<i32>(size) - vec2(1);
    var sum = vec4(0.);
    var changed = false;
    for (var j = 0u; j < bulge.count; j++) {
        let y = bulge.axes[2u * (size.x + u32(p.y)) + j];
        for (var i = 0u; i < bulge.count; i++) {
            let x = bulge.axes[2u * u32(p.x) + i];
            let t = x.y + y.y;
            if bulge.pinned == 0u && t >= 1. {
                sum += associated(p);
            } else {
                changed = true;
                sum += bilinear(vec2(x.x, y.x) * inverse_scale(t), limit);
            }
        }
    }
    if !changed { return textureLoad(image, p, 0); }
    let sample = sum * select(1., 0.25, bulge.count == 2u);
    let a = clamp(sample.a, 0., 1.);
    if a <= 0. { return vec4(0.); }
    return vec4(sample.rgb / a, a);
}
