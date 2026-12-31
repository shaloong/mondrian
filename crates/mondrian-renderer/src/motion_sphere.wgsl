// Matched to motion_warp/sphere.rs. Angles enter in quarter turns.
// Range reduction bounds polynomial errors around seam and pole crossings.
fn sphere_ray(angle: f32) -> vec2f {
    let q = floor(angle+0.5);
    let x = normal((angle-q)*1.5707963267948966);
    let z = normal(x*x);
    var s = 1./362880. - divide(z,39916800.);
    s = -1./5040. + normal(z*s);
    s = 1./120. + normal(z*s);
    s = -1./6. + normal(z*s);
    s = normal(x*(1. + normal(z*s)));
    var co = 1./40320. - divide(z,3628800.);
    co = -1./720. + normal(z*co);
    co = 1./24. + normal(z*co);
    co = -0.5 + normal(z*co);
    co = 1. + normal(z*co);
    switch (i32(q)&3) {
        case 0: { return vec2f(s,co); }
        case 1: { return vec2f(co,-s); }
        case 2: { return vec2f(-s,-co); }
        default: { return vec2f(-co,s); }
    }
}

fn sphere_phase(y: f32, x: f32) -> f32 {
    let u = abs(x);
    let v = abs(y);
    let big = max(u,v);
    if big == 0. { return 0.; }
    let small = min(u,v);
    let shift = small > normal(0.41421357*big);
    let t = divide(select(small,small-big,shift),select(big,small+big,shift));
    let z = normal(t*t);
    var series : f32 = 1./19.;
    series = 1./17. - normal(z*series);
    series = 1./15. - normal(z*series);
    series = 1./13. - normal(z*series);
    series = 1./11. - normal(z*series);
    series = 1./9. - normal(z*series);
    series = 1./7. - normal(z*series);
    series = 1./5. - normal(z*series);
    series = 1./3. - normal(z*series);
    var a = normal(t*(1.-normal(z*series)));
    if shift { a += 0.7853981633974483; }
    if v > u { a = 1.5707963267948966 - a; }
    if x < 0. { a = 3.141592653589793 - a; }
    return select(a,-a,y<0.);
}

fn sphere_dot(row: vec3f, dir: vec3f) -> f32 {
    let xy = normal(row.x*dir.x) + normal(row.y*dir.y);
    return normal(xy) + normal(row.z*dir.z);
}

fn sphere_position(uv: vec2f, size: vec2f) -> vec2f {
    let lon = sphere_ray(normal((uv.x-0.5)*(4.*c.header.y)));
    let lat = sphere_ray(normal((0.5-uv.y)*(2.*c.header.z)));
    let dir = vec3f(normal(lat.y*lon.x),lat.x,normal(lat.y*lon.y));
    let x = sphere_dot(vec3f(c.header.w,c.window.xy),dir);
    let y = sphere_dot(vec3f(c.window.zw,c.projection.x),dir);
    let z = sphere_dot(c.projection.yzw,dir);
    let u = 0.5 + divide(sphere_phase(x,z),6.283185307179586);
    let horizontal = rounded_sqrt(normal(x*x)+normal(z*z));
    let v = 0.5 - divide(sphere_phase(y,horizontal),3.141592653589793);
    return normal2(vec2f(fract(u),clamp(v,0.,1.))*size) - 0.5;
}
