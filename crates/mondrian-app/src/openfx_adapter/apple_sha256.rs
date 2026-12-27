//! The resident scanner owns an opaque CommonCrypto context.
use std::ffi::c_void;
use std::ptr::NonNull;

unsafe extern "C" {
    fn mondrian_openfx_sha256_create() -> *mut c_void;
    fn mondrian_openfx_sha256_update(context: *mut c_void, bytes: *const u8, length: u32);
    fn mondrian_openfx_sha256_digest(context: *const c_void, bytes: *mut u8);
    fn mondrian_openfx_sha256_destroy(context: *mut c_void);
}

pub(super) struct ResidentSha256(NonNull<c_void>);

// SAFETY: The CommonCrypto SHA-256 context contains only the hash state.
// Moving its exclusive owner does not share the context or transfer any
// thread-bound resource.
unsafe impl Send for ResidentSha256 {}

impl ResidentSha256 {
    pub(super) fn new() -> Option<Self> {
        // SAFETY: Successful creation gives Rust one initialized context.
        NonNull::new(unsafe { mondrian_openfx_sha256_create() }).map(Self)
    }

    pub(super) fn update(&mut self, bytes: &[u8]) {
        let length = u32::try_from(bytes.len()).expect("resident scan chunk fits CC_LONG");
        // SAFETY: The exclusive context and immutable bytes outlive the call.
        unsafe { mondrian_openfx_sha256_update(self.0.as_ptr(), bytes.as_ptr(), length) };
    }

    pub(super) fn digest(&self) -> [u8; 32] {
        let mut bytes = [0u8; 32];
        // SAFETY: The shim reads the live context and writes one SHA-256 digest.
        unsafe { mondrian_openfx_sha256_digest(self.0.as_ptr(), bytes.as_mut_ptr()) };
        bytes
    }
}

impl Drop for ResidentSha256 {
    fn drop(&mut self) {
        // SAFETY: This is the sole owner of the context created by the shim.
        unsafe { mondrian_openfx_sha256_destroy(self.0.as_ptr()) };
    }
}
