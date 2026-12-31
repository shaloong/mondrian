// Fields are self-describing. Status is 0 for usable, 1 for scene cut,
// 2 for malformed input. A consumer must not use a nonzero status.
struct MotionField {
    header: vec4u, // width, height, step, status
    grid: vec4u,   // columns, rows, reserved, reserved
    nodes: array<vec2u>,
}

fn flow_unpack(value:u32) -> vec4i {
    return vec4i((vec4u(value) >> vec4u(0u,8u,16u,24u)) & vec4u(255u));
}
fn flow_pack(v:vec4i) -> u32 {
    let p = vec4u(v);
    return p.x | (p.y<<8u) | (p.z<<16u) | (p.w<<24u);
}
fn flow_delta(word:u32) -> vec2i {
    return vec2i(bitcast<i32>(word<<16u)>>16u,bitcast<i32>(word)>>16u);
}
fn flow_pack_delta(d:vec2i) -> u32 {
    return (bitcast<u32>(d.x) & 65535u) | (bitcast<u32>(d.y) << 16u);
}
fn flow_compact(g:vec4i) -> vec3i {
    return vec3i(g.x,(g.y-g.z+256)/2,g.w);
}
fn flow_residual(a:vec4i,b:vec4i) -> i32 {
    let d=abs(a-b);
    return min(96,d.x+((d.y+d.z)>>1u)+d.w);
}
fn flow_chroma(v:f32,a:f32) -> i32 {
    return i32(128.5+divide(rounded(rounded(127.*a)*v),rounded(0.5+abs(v))));
}
fn flow_guide(pixel:vec4f,coeff:vec3f) -> vec4i {
    let a=clamp(pixel.w,0.,1.);
    let p=clamp(pixel.xyz,vec3f(-65504.),vec3f(65504.));
    let y=rounded(rounded(rounded(p.x*coeff.x)+rounded(p.y*coeff.y))+rounded(p.z*coeff.z));
    let shoulder=divide(rounded(select(64.,191.,y>=0.)*y),rounded(0.5+abs(y)));
    return vec4i(i32(64.5+rounded(a*shoulder)),flow_chroma(p.x-y,a),flow_chroma(p.z-y,a),i32(rounded(a*255.)+0.5));
}
