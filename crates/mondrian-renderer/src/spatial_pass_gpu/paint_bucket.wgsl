// slots 0..3 contain selection, shaping, mix and fill controls. Gaussian
// taps start at slot 4. Every stage uses the same immutable controls.
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var output_image: texture_storage_2d<rgba32float,write>;
@group(0) @binding(2) var<uniform> controls: array<vec4u,25>;
@group(0) @binding(3) var<storage,read_write> data: array<u32>;

const EMPTY = 0xffffffffu;
const ROOT = 0x80000000u;
var<workgroup> links: array<atomic<u32>,64>;

fn index_of(p: vec2u) -> u32 {
    return p.y * textureDimensions(image).x + p.x;
}

fn seed_pixel() -> vec4f {
    let width = textureDimensions(image).x;
    let seed = controls[0].x;
    return textureLoad(image, vec2u(seed % width, seed / width), 0);
}

// Compare integer codes. Adding 0.5 before floor can move a value just
// below the midpoint across the boundary, and round() ties to even.
fn quantize(x: f32) -> i32 {
    let scaled = rounded(x * 255.);
    let low = floor(scaled);
    return i32(low) + i32(scaled - low >= 0.5);
}

fn codes(raw: vec4f) -> vec4i {
    let is_nan = (bitcast<vec4u>(raw) & vec4u(0x7fffffffu)) > vec4u(0x7f800000u);
    let p = select(saturate(raw), vec4f(0.), is_nan);
    let choice = controls[0].y;
    if choice == 6u {
        let rgb = rounded4(p * vec4f(0.2126, 0.7152, 0.0722, 0.));
        return vec4i(quantize(rounded(rgb.r + rgb.g) + rgb.b), 0, 0, 0);
    }
    if choice >= 3u { return vec4i(0, 0, 0, quantize(p.a)); }
    return vec4i(quantize(p.r), quantize(p.g), quantize(p.b), quantize(p.a));
}

fn accepts(candidate: vec4i, seed: vec4i) -> bool {
    let t = i32(controls[0].z);
    switch controls[0].y {
        case 1u: { return all(abs(candidate - seed) <= vec4i(t)); }
        case 2u: { return all(abs(candidate.rgb - seed.rgb) <= vec3i(t)); }
        case 3u: { return seed.a <= t && candidate.a <= t; }
        case 4u: { return seed.a >= 255 - t && candidate.a >= 255 - t; }
        case 5u: {
            if seed.a <= t { return candidate.a <= t; }
            return seed.a >= 255 - t && candidate.a >= 255 - t;
        }
        default: { return abs(candidate.r - seed.r) <= t; }
    }
}

fn tile_root(i: u32) -> u32 {
    var p = i;
    var parent = atomicLoad(&links[p]);
    while parent < p {
        p = parent;
        parent = atomicLoad(&links[p]);
    }
    return parent;
}

// Every link strictly decreases. If another lane has already linked the
// larger root, merge that previous parent with the smaller root as well.
// The larger endpoint strictly decreases on each retry (at most 63).
fn link_pair(i: u32, j: u32) {
    var a = i;
    var b = j;
    loop {
        let x = tile_root(a);
        let y = tile_root(b);
        if x == EMPTY || y == EMPTY || x == y { return; }
        let hi = max(x,y);
        let lo = min(x,y);
        let previous = atomicMin(&links[hi],lo);
        if previous == hi { return; }
        a = previous;
        b = lo;
    }
}

@compute @workgroup_size(8,8)
fn label_tiles(@builtin(global_invocation_id) id: vec3u,
               @builtin(local_invocation_index) lane: u32,
               @builtin(workgroup_id) tile: vec3u) {
    let valid = all(id.xy < textureDimensions(image));
    var selected = false;
    if valid {
        selected = accepts(codes(textureLoad(image, id.xy, 0)), codes(seed_pixel()));
    }
    atomicStore(&links[lane],select(EMPTY, lane, selected));
    workgroupBarrier();
    if selected {
        if lane % 8u != 0u { link_pair(lane, lane - 1u); }
        if lane >= 8u { link_pair(lane, lane - 8u); }
    }
    workgroupBarrier();
    if valid {
        var value = EMPTY;
        if selected {
            let representative = tile_root(lane);
            let coord = 8u * tile.xy + vec2u(representative % 8u, representative / 8u);
            value = select(index_of(coord), ROOT, representative == lane);
        }
        data[index_of(id.xy)] = value;
    }
}

// All roots are ranked. Each level writes to disjoint parent rectangles
// and a single lane performs all unions within one rectangle. An initial
// tile link and at most floor(log2(pixel count)) rank links reach a root.
fn root(i: u32) -> u32 {
    var p = i;
    var parent = data[p];
    while parent < ROOT {
        p = parent;
        parent = data[p];
    }
    return select(p, EMPTY, parent == EMPTY);
}

fn merge(i: u32, j: u32) {
    let a = root(i);
    let b = root(j);
    if a == b { return; }
    let rank_a = data[a];
    let rank_b = data[b];
    if rank_a < rank_b {
        data[a] = b;
    } else {
        data[b] = a;
        if rank_a == rank_b { data[a] = rank_a + 1u; }
    }
}

// The first half of the contact list crosses the vertical seam. The second
// half crosses the horizontal seam. Absent children leave a clipped edge.
fn endpoint(origin: vec2u, side: u32, contact: u32) -> vec2u {
    let half_side = side / 2u;
    return origin + select(vec2u(half_side,contact),
        vec2u(contact - side,half_side), contact >= side);
}

fn adjacent(p: vec2u, step: u32) -> bool {
    let i = index_of(p);
    return data[i] != EMPTY && data[i - step] != EMPTY;
}

@compute @workgroup_size(8,8)
fn join_tiles(@builtin(workgroup_id) tile: vec3u,
              @builtin(num_workgroups) groups: vec3u,
              @builtin(local_invocation_index) lane: u32) {
    let size = textureDimensions(image);
    // The widest axis of length D has G = ceil(D / side) groups.
    // At every actual merge, side/2 < D/G <= side and side is a power of two.
    let side = 1u << (32u - countLeadingZeros((max(size.x,size.y)-1u)/max(groups.x,groups.y)));
    let origin = side * tile.xy;
    let count = side * 2u;
    // Compact independent seam contacts into workgroup bits. Contiguous
    // contacts between the same two child rectangles need only one union.
    for (var base = 0u; base < count; base += 2048u) {
        atomicStore(&links[lane], 0u);
        workgroupBarrier();
        storageBarrier();
        let end = min(count,base+2048u);
        for (var k = base + lane; k < end; k += 64u) {
            let p = endpoint(origin, side, k);
            if any(p >= size) { continue; }
            let step = select(1u,size.x,k >= side);
            if !adjacent(p,step) { continue; }
            if k % (side / 2u) != 0u {
                let prev = p - select(vec2u(0,1),vec2u(1,0), k >= side);
                if adjacent(prev,step) { continue; }
            }
            atomicOr(&links[(k-base)/32u],1u << (k%32u));
        }
        storageBarrier();
        workgroupBarrier();
        if lane == 0u {
            for (var k = base; k < end; k += 32u) {
                var bits = atomicLoad(&links[(k-base)/32u]);
                while bits != 0u {
                    let contact = k + countTrailingZeros(bits);
                    let i = index_of(endpoint(origin,side,contact));
                    merge(i,i-select(1u,size.x,contact >= side));
                    bits &= bits - 1u;
                }
            }
        }
        workgroupBarrier();
    }
}

fn member(p: vec2u) -> f32 {
    var selected: bool;
    if controls[0].z == 255u {
        selected = true;
    } else if controls[0].y == 5u {
        selected = accepts(codes(textureLoad(image,p,0)),codes(seed_pixel()));
    } else {
        let label = root(index_of(p));
        selected = label != EMPTY && label == root(controls[0].x);
    }
    return f32(selected != (controls[1].y != 0u));
}

fn mask_offset() -> u32 {
    // A global selection with antialiasing needs only one mask plane.
    if controls[2].z != 0u && controls[0].w == 1u { return 0u; }
    let size = textureDimensions(image);
    return size.x * size.y;
}

@compute @workgroup_size(8,8)
fn resolve_mask(@builtin(global_invocation_id) id: vec3u) {
    if any(id.xy >= textureDimensions(image)) { return; }
    data[mask_offset()+index_of(id.xy)] = u32(member(id.xy));
}

fn binary(p: vec2u) -> f32 {
    return f32(data[mask_offset()+index_of(p)]);
}

fn filter_axis(p: vec2u, vertical: bool) -> f32 {
    let radius = i32(controls[1].x);
    let stroke = controls[0].w;
    let size = textureDimensions(image);
    let axis = select(vec2i(1,0),vec2i(0,1),vertical);
    var value = select(0.,1.,stroke >= 4u);
    for (var delta = -radius; delta <= radius; delta++) {
        let q = vec2u(vec2i(p) + delta*axis);
        var sample = 0.;
        if all(q < size) {
            if vertical {
                sample = bitcast<f32>(data[index_of(q)]);
            } else {
                sample = binary(q);
            }
        }
        if stroke == 2u {
            let tap = u32(delta+radius);
            let weight = bitcast<f32>(controls[4u+tap/4u][tap%4u]);
            value += rounded(weight * sample);
        } else if stroke == 3u {
            if sample > 0. { return 1.; }
        } else if sample == 0. { return 0.; }
    }
    return value;
}

@compute @workgroup_size(8,8)
fn horizontal(@builtin(global_invocation_id) id: vec3u) {
    if any(id.xy >= textureDimensions(image)) { return; }
    data[index_of(id.xy)] = bitcast<u32>(filter_axis(id.xy,false));
}

fn coverage(p: vec2u) -> f32 {
    let stroke = controls[0].w;
    if stroke == 1u {
        var sum = 0.;
        for (var y = -1; y <= 1; y++) {
            for (var x = -1; x <= 1; x++) {
                let q = vec2u(vec2i(p)+vec2i(x,y));
                if all(q < textureDimensions(image)) {
                    sum += binary(q)*f32((2-abs(x))*(2-abs(y)));
                }
            }
        }
        return sum/16.;
    }
    if controls[1].x == 0u {
        if stroke == 5u { return 0.; }
        return member(p);
    }
    let shaped = saturate(filter_axis(p,true));
    if stroke == 5u { return binary(p) - shaped; }
    return shaped;
}

fn interpolate(a: vec4f,b: vec4f,t: f32) -> vec4f {
    if t <= 0. { return a; }
    if t >= 1. { return b; }
    return a + rounded4((b-a)*t);
}

fn compose(pixel: vec4f, m: f32, index: u32) -> vec4f {
    let ink = bitcast<vec4f>(controls[3]);
    let mode = controls[1].z;
    let opacity = bitcast<f32>(controls[2].y);
    if mode == 1u {
        if m <= 0. { return vec4f(0.); }
        return vec4f(ink.rgb,rounded(ink.a*m)*opacity);
    }
    var amount = saturate(rounded(m*opacity));
    if amount <= 0. { return pixel; }
    if mode == 3u {
        if f32(hash_u32(index)) / 4294967296. > amount { return pixel; }
        amount = 1.;
    }
    let rgb = blend_rgb(controls[1].w,pixel.rgb,ink.rgb);
    var result = interpolate(pixel,vec4f(rgb,ink.a),amount);
    if controls[0].y == 2u || controls[0].y == 6u { result.a = pixel.a; }
    return result;
}

@compute @workgroup_size(8,8)
fn finish(@builtin(global_invocation_id) id: vec3u) {
    let p = id.xy;
    if any(p >= textureDimensions(image)) { return; }
    let pixel = textureLoad(image,p,0);
    var normal = pixel;
    var m = 0.;
    if controls[0].x != EMPTY {
        m = coverage(p);
        normal = compose(pixel,m,index_of(p));
    }
    let preview = bitcast<f32>(controls[2].x);
    textureStore(output_image, p, interpolate(normal,vec4f(vec3f(m),1.),preview));
}
