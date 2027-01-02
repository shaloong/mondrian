// Both inputs are the same stage-entering edge at exact author instants.
struct Controls {
    windows: array<vec4<f32>, 6>, // x, y, width, height; black, white, mid per image
    luma_and_count: vec4<f32>,
    min_luma_and_span: vec4<f32>,
    midpoint_range: vec4<f32>,
    epsilon_and_gains: vec4<f32>,
}

@group(0) @binding(0) var current: texture_2d<f32>;
@group(0) @binding(1) var reference: texture_2d<f32>;
@group(0) @binding(2) var output_image: texture_storage_2d<rgba32float, write>;
@group(0) @binding(3) var<uniform> ctrl: Controls;
// RGB means and validity, then reused to communicate one validated map.
@group(0) @binding(4) var<storage, read_write> data: array<vec4<f32>, 6>;

fn eligible(p: vec4<f32>) -> bool {
    let bits = bitcast<vec4<u32>>(p) & vec4<u32>(0x7fffffffu);
    return p.a > 0.0 && all(bits < vec4<u32>(0x7f800000u));
}

struct Weighted {
    r: Pair, g: Pair, b: Pair, weight: Pair,
}

fn merge(a: Weighted, b: Weighted) -> Weighted {
    return Weighted(add_pair(a.r, b.r), add_pair(a.g, b.g),
        add_pair(a.b, b.b), add_pair(a.weight, b.weight));
}

var<workgroup> partials: array<Weighted, 128>;

// Each group visits one bounded rectangle once. The largest possible
// rectangle has 10,201 texels. Every lane participates in the reduction.
@compute @workgroup_size(128)
fn collect(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let index = group.x * 3u + group.y;
    let rect = vec4<u32>(ctrl.windows[index]);
    var accum: Weighted;
    for (var i = lane; i < rect.z * rect.w; i += 128u) {
        let xy = vec2<i32>(rect.xy + vec2<u32>(i % rect.z, i / rect.z));
        var pixel: vec4<f32>;
        if (group.x == 0u) { pixel = textureLoad(current, xy, 0); }
        else { pixel = textureLoad(reference, xy, 0); }
        if (eligible(pixel)) {
            let p = saturate(pixel);
            accum = merge(accum, Weighted(product(p.r, p.a), product(p.g, p.a),
                product(p.b, p.a), Pair(p.a, 0.0)));
        }
    }
    partials[lane] = accum;
    workgroupBarrier();
    for (var step_size = 64u; step_size > 0u; step_size >>= 1u) {
        if (lane < step_size) {
            partials[lane] = merge(partials[lane], partials[lane + step_size]);
        }
        workgroupBarrier();
    }
    if (lane == 0u) {
        let total = partials[0];
        var anchor = vec4<f32>(0.0);
        if (total.weight.x > 0.0) {
            anchor = vec4<f32>(div_pair(total.r, total.weight).x,
                div_pair(total.g, total.weight).x, div_pair(total.b, total.weight).x, 1.0);
        }
        data[index] = saturate(anchor);
    }
}

fn below(a: Pair, b: Pair) -> bool {
    return a.x < b.x || (a.x == b.x && a.y < b.y);
}

fn near_zero(x: Pair) -> bool {
    let epsilon = ctrl.epsilon_and_gains.xy;
    return !below(x, -epsilon) && !below(epsilon, x);
}

fn gain_allowed(x: Pair) -> bool {
    return !below(x, Pair(ctrl.epsilon_and_gains.z, 0.0)) &&
        !below(Pair(ctrl.epsilon_and_gains.w, 0.0), x);
}

fn valid_position(x: Pair) -> bool {
    return !below(x, ctrl.midpoint_range.xy) && below(x, ctrl.midpoint_range.zw);
}

fn luma(v: vec3<f32>) -> Pair {
    let c = ctrl.luma_and_count.xyz;
    return add_pair(add_pair(product(v.r, c.r), product(v.g, c.g)), product(v.b, c.b));
}

const ONE = Pair(1.0, 0.0);

// One invocation validates all channels before publishing anything. The
// implicit identity preserves extended RGB values without a final clamp.
@compute @workgroup_size(1)
fn derive() {
    let count = u32(ctrl.luma_and_count.w);
    let black = data[0];
    let ref_black = data[3];
    let ref_mid = data[5];
    data[5] = vec4<f32>(0.0);
    if (black.a == 0.0 || ref_black.a == 0.0) { return; }
    if (count == 1u) {
        let y = luma(black.rgb);
        let ry = luma(ref_black.rgb);
        if (below(y, ctrl.min_luma_and_span.xy) || below(ry, ctrl.min_luma_and_span.xy)) {
            return;
        }
        let gain = div_pair(ry, y);
        if (!gain_allowed(gain) || near_zero(add_pair(gain, -ONE))) { return; }
        data[0] = vec4<f32>(gain.x);
        data[1] = vec4<f32>(0.0);
        data[5] = vec4<f32>(1.0);
        return;
    }
    let white = data[1];
    let ref_white = data[4];
    let mid = data[2];
    if (white.a == 0.0 || ref_white.a == 0.0) { return; }
    if (count == 3u && (mid.a == 0.0 || ref_mid.a == 0.0)) { return; }
    var identity = true;
    var scale: vec3<f32>;
    var offset: vec3<f32>;
    var gamma: vec3<f32>;
    for (var ch = 0u; ch < 3u; ch += 1u) {
        let span = sum(white[ch], -black[ch]);
        let ref_span = sum(ref_white[ch], -ref_black[ch]);
        let threshold = ctrl.min_luma_and_span.zw;
        if (!below(threshold, span) || !below(threshold, ref_span)) { return; }
        let gain = div_pair(ref_span, span);
        if (!gain_allowed(gain)) { return; }
        let bias = add_pair(Pair(ref_black[ch], 0.0), -mul_pair(gain, Pair(black[ch], 0.0)));
        identity = identity && near_zero(add_pair(gain, -ONE)) && near_zero(bias);
        if (count == 3u) {
            let u = div_pair(sum(mid[ch], -black[ch]), span);
            let v = div_pair(sum(ref_mid[ch], -ref_black[ch]), ref_span);
            if (!valid_position(u) || !valid_position(v)) { return; }
            // For 0<u,v<1, gamma in [1/4,4] iff v >= u^4 and u >= v^4.
            // This preserves inclusive endpoints even when log rounding
            // puts a quotient one ulp outside the permitted interval.
            let u2 = mul_pair(u, u);
            let v2 = mul_pair(v, v);
            if (below(v, mul_pair(u2, u2)) || below(u, mul_pair(v2, v2))) { return; }
            let power = div_pair(ln_pair(v), ln_pair(u));
            identity = identity && near_zero(add_pair(power, -ONE));
            scale[ch] = span.x;
            offset[ch] = ref_span.x;
            gamma[ch] = power.x;
        } else {
            scale[ch] = gain.x;
            offset[ch] = bias.x;
        }
    }
    if (identity) { return; }
    data[0] = vec4<f32>(scale, 0.0);
    data[1] = vec4<f32>(offset, 0.0);
    data[2] = black;
    data[3] = ref_black;
    data[4] = vec4<f32>(gamma, 0.0);
    data[5] = vec4<f32>(1.0);
}

@compute @workgroup_size(16, 16)
fn apply_map(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id.xy >= textureDimensions(current))) { return; }
    let xy = vec2<i32>(id.xy);
    let p = textureLoad(current, xy, 0);
    var result = p;
    if (data[5].w > 0.0 && eligible(p)) {
        var mapped: vec3<f32>;
        if (ctrl.luma_and_count.w == 3.0) {
            let u = saturate((p.rgb - data[2].rgb) / data[0].rgb);
            mapped = data[3].rgb + data[1].rgb * pow(u, data[4].rgb);
        } else {
            mapped = p.rgb * data[0].rgb + data[1].rgb;
        }
        result = vec4<f32>(saturate(mapped), p.a);
    }
    textureStore(output_image, xy, result);
}
