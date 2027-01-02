// Shared output transfer functions after the last linear operation.
// Nominal PQ peak is 10000 nits. HLG includes the reference display OOTF.

const M1 = 2610.0 / 16384.0;
const M2 = 2523.0 / 32.0;
const C1 = 3424.0 / 4096.0;
const C2 = 2413.0 / 128.0;
const C3 = 2392.0 / 128.0;

fn encode_pq(v: f32) -> f32 {
    let p = pow(clamp(v, 0.0, 1.0), M1);
    // Evaluate the departure from unity first for codes close to peak.
    let d = ((1.0 - C1) - (C2 - C3) * p) / (1.0 + C3 * p);
    return pow(1.0 - d, M2);
}

const HLG_LUMA = vec3<f32>(0.2627, 0.6780, 0.0593);
const HLG_CURVE = vec3<f32>(0.17883277, 0.28466892, 0.55991073);

fn hlg_final_oetf(v: f32) -> f32 {
    if (v <= 1.0 / 12.0) { return sqrt(3.0 * v); }
    return HLG_CURVE.x * log(12.0 * v - HLG_CURVE.y) + HLG_CURVE.z;
}

fn finish_hlg(rgb: vec3<f32>) -> vec3<f32> {
    let v = max(rgb, vec3<f32>(0.0));
    let y = dot(v, HLG_LUMA);
    if (y <= 0.0) { return vec3<f32>(0.0); }
    let e = v / pow(y, 1.0 / 6.0);
    return vec3<f32>(hlg_final_oetf(e.r), hlg_final_oetf(e.g), hlg_final_oetf(e.b));
}
