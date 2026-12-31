// Weighted coverage is already selected from the original ID bits.
// Inputs outside the data window carry no geometric coverage.
fn weighted_sample(p:vec2u) -> f32 {
    let v = texel(p);
    if !(v.w == 1. && all(v.yz == vec2f(0.)) && v.x >= 0. && v.x <= 1.) { return 0.; }
    return select(select(0., 1., v.x >= 0.5), v.x, params.selection.y != 0u);
}

fn weighted_output(p: vec2u, weight: f32) {
    var color = textureLoad(source_image, p, 0);
    if params.selection.z != 0u {
        color = vec4f(vec3f(weight), 1.);
    } else if params.selection.x == 0u {
        color.a = min(clamp(color.a, 0., 1.), weight);
    } else {
        color[params.selection.x - 1u] = weight;
    }
    textureStore(output_image, p, color);
}

// Load each rank-reduced value once per workgroup. Both axes run a 16x16
// output tile with two 20-pixel aprons in at most 3584 bytes of shared memory.
var<workgroup> weighted_tile: array<f32, 896>;

fn weighted_span(id: vec3u, lid: vec3u, vertical_pass: bool) {
    let size = textureDimensions(source_image);
    let radius = params.window.x;
    let halo = params.window.z;
    let stride = 16u + 2u * halo;
    let line = select(id.y, id.x, vertical_pass);
    let lane = select(lid.x, lid.y, vertical_pass);
    let block = select(id.x,id.y,vertical_pass) - lane;
    let base = select(lid.y,lid.x,vertical_pass) * stride;
    let length = select(size.x, size.y, vertical_pass);
    for (var t = lane; t < stride; t += 16u) {
        let position = min(max(halo,block+t)-halo, length-1u);
        if vertical_pass {
            let x = min(line, size.x-1u);
            weighted_tile[base+t] = temporary[position * size.x+x];
        } else {
            weighted_tile[base+t] = weighted_sample(vec2u(position,min(line,size.y-1u)));
        }
    }
    workgroupBarrier();
    if any(id.xy >= size) { return; }
    let center = base + lane + halo;
    let shrink = params.selection.w != 0u;
    var value = weighted_tile[center];
    for (var t=1u; t<=halo; t++) {
        let a = weighted_tile[center-t];
        let b = weighted_tile[center+t];
        let candidate = select(max(value,max(a,b)),min(value,min(a,b)),shrink);
        if t>radius {
            value += (candidate-value)*bitcast<f32>(params.window.y);
        } else {
            value = candidate;
        }
    }
    if vertical_pass {
        weighted_output(id.xy,value);
    } else {
        temporary[id.y * size.x+id.x] = value;
    }
}

@compute @workgroup_size(8,8)
fn weighted_direct(@builtin(global_invocation_id) id:vec3u) {
    if any(id.xy >= textureDimensions(source_image)) {return;}
    weighted_output(id.xy,weighted_sample(id.xy));
}

@compute @workgroup_size(16,16)
fn weighted_horizontal(@builtin(global_invocation_id) id:vec3u,@builtin(local_invocation_id) lid:vec3u) {
    weighted_span(id,lid,false);
}

@compute @workgroup_size(16,16)
fn weighted_vertical(@builtin(global_invocation_id) id:vec3u,@builtin(local_invocation_id) lid:vec3u) {
    weighted_span(id,lid,true);
}
