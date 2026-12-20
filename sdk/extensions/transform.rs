//! Alpha v1 scalar guest. The package builder supplies one trusted source file.
#![no_std]

mod guest {
    include!(env!("MONDRIAN_TRANSFORM_SOURCE"));
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}

// SAFETY: this crate owns the export. The worker calls this exact scalar ABI.
#[unsafe(no_mangle)]
pub extern "C" fn transform(component: u32, value: f32) -> f32 {
    guest::transform(component, value)
}
