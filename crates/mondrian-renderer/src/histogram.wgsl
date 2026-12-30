// Shared storage ABI. The producer allocates a fresh zeroed buffer per
// window. Only the shadow/highlight refinement writes dark and bright.
struct FrameHistogram {
    rgb: array<atomic<u32>,768>,
    luma: array<atomic<u32>,256>,
    count: atomic<u32>,
    dark: atomic<u32>,
    bright: atomic<u32>,
    cut_before: u32,
    // Separate scalar locations permit independent RGB workgroup writes
    // even on backends that update vector components via read-modify-write.
    lower: array<f32,4>,
    upper: array<f32,4>,
}
struct HistogramData {
    // Inclusive start/end, current index and number of selected samples.
    run: vec4u,
    frames: array<FrameHistogram,5>,
}

fn hist_eligible(v:vec4f)->bool {
    let bits=bitcast<vec4u>(v);
    return all((bits & vec4u(0x7fffffffu))<vec4u(0x7f800000u))
        && bits.w>0u && bits.w<0x80000000u;
}

// Round individual operations to retain the scalar positive-luma predicate.
fn hist_active_luma(v:vec4f,coeff:vec3f)->f32 {
    if !hist_eligible(v) { return 0.; }
    let rg=round32(round32(v.r*coeff.r)+round32(v.g*coeff.g));
    let y=round32(rg+round32(v.b*coeff.b));
    return select(0.,y,y>0. && bitcast<u32>(y)<0x7f800000u);
}

fn hist_quantize(value:f32)->u32 {
    let code=round32(clamp(value,0.,1.)*255.);
    let base=u32(code);
    return base+select(0u,1u,code>=f32(base)+0.5);
}
