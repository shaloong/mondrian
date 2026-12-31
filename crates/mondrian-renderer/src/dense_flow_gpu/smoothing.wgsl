// Matches dense_flow/smoothing.rs. A dispatch boundary separates the
// two lattice colors. No invocation can read another invocation's write.
fn flow_diffuse(id: vec3u, parity: u32) {
    let p = vec2u(id.x * 2u + ((id.y ^ parity) & 1u), id.y);
    if any(p >= ctrl.grid.xy) || field.header.w != 0u { return; }
    let start = id.z * ctrl.grid.x * ctrl.grid.y;
    let idx = start + p.y * ctrl.grid.x + p.x;
    let node = field.nodes[idx];
    let guide = flow_unpack(node.y);
    if guide.w <= 1 { return; }
    let prior = i32(ctrl.flags.z) * (255 - guide.w) / 256;
    var total = 1024 + prior;
    var sum = flow_delta(node.x) * 1024 + flow_delta(stats.prior[id.z]) * (16 * prior);
    let offsets = array<vec2i,4>(vec2i(-1,0),vec2i(1,0),vec2i(0,-1),vec2i(0,1));
    for(var k=0u;k<4u;k++){
        let q = vec2u(vec2i(p) + offsets[k]);
        if any(q >= ctrl.grid.xy) { continue; }
        let other = field.nodes[start + q.y * ctrl.grid.x + q.x];
        let neighbor = flow_unpack(other.y);
        if neighbor.w <= 1 { continue; }
        let d = abs(guide.xyz - neighbor.xyz);
        let weight = i32(ctrl.flags.w) * max(96 - d.x - d.y - d.z,0) * neighbor.w / (96*256);
        sum += flow_delta(other.x) * weight;
        total += weight;
    }
    field.nodes[idx].x = flow_pack_delta((sum + sign(sum) * (total / 2)) / vec2i(total));
}
@compute @workgroup_size(8,8)
fn flow_even(@builtin(global_invocation_id) id:vec3u) { flow_diffuse(id,0u); }
@compute @workgroup_size(8,8)
fn flow_odd(@builtin(global_invocation_id) id:vec3u) { flow_diffuse(id,1u); }
