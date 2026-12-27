//! Float32 sample admission for the native OpenFX render boundary.

use std::ffi::{c_int, c_void};
use std::slice;

/// The bridge lends a contiguous, initialized Float32 span for this call.
/// The span must be readable, Float32-aligned and stable until this returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn mondrian_openfx_float_samples_are_finite(
    samples: *const c_void,
    count: usize,
) -> c_int {
    if count == 0 {
        return 1;
    }
    let samples = samples.cast::<f32>();
    if samples.is_null() || !samples.is_aligned() || count > isize::MAX as usize / size_of::<f32>()
    {
        return 0;
    }
    // SAFETY: Accepted C++ output rows and Metal readback spans remain owned
    // and initialized for this synchronous borrow. The range fits in isize.
    let samples = unsafe { slice::from_raw_parts(samples, count) };
    c_int::from(mondrian_core::float_samples::all_finite(samples))
}
