// The host crops a window of at most 401 x 401 pixels. No output invocation
// traverses the window. Only the bounded reduction kernels touch the samples.
struct Controls {
    rect: vec4u,
    luma_blend: vec4f,
    // statistic, preserve alpha, final run buffer offset, merge input run length
    options: vec4u,
}
struct Reduction {
    colour: vec4f,
    // Mode only. Two banks of (quantised key, row-major sample number).
    entries: array<vec2u>,
}
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var output: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<uniform> controls: Controls;
@group(0) @binding(3) var<storage,read_write> result: Reduction;

var<workgroup> partial: array<vec4u,256>;
var<workgroup> bins: array<atomic<u32>,768>;
var<workgroup> prefix: vec3u;
var<workgroup> rank: vec3u;
var<workgroup> visible: u32;

fn size() -> u32 {
    return controls.rect.z * controls.rect.w;
}

fn pixel(index: u32) -> vec4f {
    let width = controls.rect.z;
    return textureLoad(image, controls.rect.xy + vec2u(index % width, index / width), 0);
}

// Fold a weighted window or a sorted run of equally weighted samples. The
// workgroup always adds in a fixed order, independent of subgroup scheduling.
fn average(lane: u32, first: u32, count: u32, sorted: bool) {
    var sum = vec4f(0.0);
    var error = vec4f(0.0);
    for (var i = lane; i < count; i += 256u) {
        var index = i;
        if sorted {
            index = result.entries[first + i].y;
        }
        let p = pixel(index);
        let weight = select(clamp(p.a, 0.0, 1.0), 1.0, sorted);
        if weight > 0.0 {
            let add = vec4f(p.rgb * weight, weight) - error;
            let next = sum + add;
            error = (next - sum) - add;
            sum = next;
        }
    }
    partial[lane] = bitcast<vec4u>(sum);
    workgroupBarrier();
    for (var step = 128u; step != 0u; step >>= 1u) {
        if lane < step {
            partial[lane] = bitcast<vec4u>(bitcast<vec4f>(partial[lane])
                + bitcast<vec4f>(partial[lane + step]));
        }
        workgroupBarrier();
    }
    if lane == 0u {
        let total = bitcast<vec4f>(partial[0]);
        var fill = vec4f(0.0);
        if total.a > 0.0 {
            var colour = total.rgb / total.a;
            if controls.options.x == 3u {
                colour = vec3f(dot(colour, controls.luma_blend.xyz));
            }
            fill = vec4f(colour, 1.0);
        }
        result.colour = fill;
    }
}

@compute @workgroup_size(256)
fn mean(@builtin(local_invocation_index) lane: u32) {
    average(lane, 0u, size(), false);
}

// Exact per-channel lower median. Flip the sign bit of positive values and
// invert all bits of negative values to reproduce the CPU float total order.
@compute @workgroup_size(256)
fn median(@builtin(local_invocation_index) lane: u32) {
    var mask = 0u;
    for (var digit = 0u; digit < 4u; digit++) {
        let shift = 24u - 8u * digit;
        for (var c = 0u; c < 3u; c++) {
            atomicStore(&bins[c * 256u + lane], 0u);
        }
        workgroupBarrier();
        for (var i = lane; i < size(); i += 256u) {
            let p = pixel(i);
            if p.a > 0.0 {
                let bits = bitcast<vec3u>(p.rgb);
                let key = select(bits ^ vec3u(0x80000000u), ~bits, bits >= vec3u(0x80000000u));
                for (var c = 0u; c < 3u; c++) {
                    if (key[c] & mask) == prefix[c] {
                        let bin = (key[c] >> shift) & 255u;
                        atomicAdd(&bins[c * 256u + bin], 1u);
                    }
                }
            }
        }
        workgroupBarrier();
        if lane == 0u {
            if digit == 0u {
                for (var i = 0u; i < 256u; i++) {
                    visible += atomicLoad(&bins[i]);
                }
                rank = vec3u((max(visible,1u) - 1u) / 2u);
            }
            for (var c = 0u; c < 3u; c++) {
                for (var i = 0u; i < 256u; i++) {
                    let count = atomicLoad(&bins[c * 256u + i]);
                    if rank[c] < count {
                        prefix[c] |= i << shift;
                        break;
                    }
                    rank[c] -= count;
                }
            }
        }
        workgroupBarrier();
        mask |= 255u << shift;
    }
    if lane == 0u {
        let bits = select(~prefix, prefix ^ vec3u(0x80000000u), prefix >= vec3u(0x80000000u));
        result.colour = select(vec4f(0.0), vec4f(bitcast<vec3f>(bits), 1.0), visible > 0u);
    }
}

fn quantise(c: f32) -> u32 {
    if c <= 0.0 { return 0u; }
    // Keep the product rounded before adding 0.5, even on contracting backends.
    // For the first bin only, 0.49999997 + 0.5 rounds up to 1 in binary32.
    let scaled = bitcast<u32>(clamp(c, 0.0, 1.0) * 255.0);
    let base = u32(bitcast<f32>(scaled));
    let threshold = select(bitcast<u32>(f32(base) + 0.5), 0x3effffffu, base == 0u);
    return base + u32(scaled >= threshold);
}

fn before(a: vec2u, b: vec2u) -> bool {
    return a.x < b.x || (a.x == b.x && a.y < b.y);
}

// Sort each 256-entry block by (bucket, original index). Transparent entries
// sort after all valid buckets. Padding sorts after transparent entries.
@compute @workgroup_size(256)
fn sort_blocks(@builtin(local_invocation_index) lane: u32, @builtin(global_invocation_id) id: vec3u) {
    var item = vec2u(0xffffffffu, id.x);
    if id.x < size() {
        let p = pixel(id.x);
        if p.a > 0.0 {
            item.x = (quantise(p.r) << 16u) | (quantise(p.g) << 8u) | quantise(p.b);
        }
    }
    for (var length = 2u; length <= 256u; length <<= 1u) {
        for (var step = length >> 1u; step > 0u; step >>= 1u) {
            partial[lane] = vec4u(item, 0u, 0u);
            workgroupBarrier();
            let other = partial[lane ^ step].xy;
            let low = ((lane & length) == 0u) == ((lane & step) == 0u);
            if before(other, item) == low {
                item = other;
            }
            workgroupBarrier();
        }
    }
    if id.x < size() {
        result.entries[id.x] = item;
    }
}

// Each unique pair has one destination: its local index plus the number of
// smaller pairs in the neighbouring run. At most ten merging dispatches.
@compute @workgroup_size(256)
fn merge_runs(@builtin(global_invocation_id) id: vec3u) {
    let i = id.x;
    let n = size();
    if i >= n { return; }
    let length = controls.options.w;
    let bank = controls.options.z;
    let item = result.entries[bank + i];
    let pair_start = i / (length * 2u) * (length * 2u);
    let neighbour = pair_start + select(length, 0u, (i & length) != 0u);
    var lo = neighbour;
    var hi = min(neighbour + length, n);
    while lo < hi {
        let mid = (lo + hi) / 2u;
        if before(result.entries[bank + mid], item) {
            lo = mid + 1u;
        } else {
            hi = mid;
        }
    }
    let dest = pair_start + i % length + (lo - neighbour);
    result.entries[(n - bank) + dest] = item;
}

fn wins(a: vec4u, b: vec4u) -> bool {
    return a.x > b.x || (a.x == b.x && a.y < b.y);
}

@compute @workgroup_size(256)
fn mode(@builtin(local_invocation_index) lane: u32) {
    let bank = controls.options.z;
    let n = size();
    var best = vec4u(0u);
    for (var i = lane; i < n; i += 256u) {
        let item = result.entries[bank + i];
        if item.x > 0xffffffu { break; }
        if i != 0u && result.entries[bank + i - 1u].x == item.x { continue; }
        var lo = i + 1u;
        var hi = n;
        while lo < hi {
            let mid = (lo + hi) / 2u;
            if result.entries[bank + mid].x == item.x {
                lo = mid + 1u;
            } else {
                hi = mid;
            }
        }
        let candidate = vec4u(lo - i, item.y, bank + i, 0u);
        if wins(candidate, best) { best = candidate; }
    }
    partial[lane] = best;
    workgroupBarrier();
    for (var step = 128u; step != 0u; step >>= 1u) {
        if lane < step && wins(partial[lane + step], partial[lane]) {
            partial[lane] = partial[lane + step];
        }
        workgroupBarrier();
    }
    let winner = partial[0];
    workgroupBarrier();
    average(lane, winner.z, winner.x, true);
}

@compute @workgroup_size(16,16)
fn fill(@builtin(global_invocation_id) id: vec3u) {
    if any(id.xy >= textureDimensions(output)) { return; }
    let p = textureLoad(image, id.xy, 0);
    let colour = result.colour;
    let blend = controls.luma_blend.w;
    if colour.a == 0.0 || blend == 1.0 {
        textureStore(output, id.xy, p);
        return;
    }
    let alpha = clamp(p.a, 0.0, 1.0);
    let preserve = controls.options.y != 0u;
    if preserve && alpha <= 0.0 {
        textureStore(output, id.xy, vec4f(0.0));
        return;
    }
    let keep = 1.0 - blend;
    let original = select(blend * alpha, blend, preserve);
    let weight = select(original + keep, 1.0, preserve);
    let rgb = (p.rgb * original + colour.rgb * keep) / weight;
    textureStore(output, id.xy, vec4f(rgb, select(weight, alpha, preserve)));
}
