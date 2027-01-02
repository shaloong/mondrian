fn associated(p: vec2<i32>) -> vec4<f32> {
    let v = textureLoad(image, p, 0);
    let a = clamp(v.a, 0., 1.);
    return vec4(v.rgb * a, a);
}

fn bilinear(base: vec2<i32>, fraction: vec2<i32>, limit: vec2<i32>) -> vec4<f32> {
    let p = clamp(base, vec2(0), limit);
    let q = min(p + vec2(1), limit);
    let inside = (base >= vec2(0)) & (base < limit);
    let f = select(vec2(0.), vec2<f32>(fraction) / 16777216., inside);
    let top = associated(p) * (1.-f.x) + associated(vec2(q.x, p.y)) * f.x;
    let bottom = associated(vec2(p.x, q.y)) * (1.-f.x) + associated(q) * f.x;
    return top * (1.-f.y) + bottom * f.y;
}
