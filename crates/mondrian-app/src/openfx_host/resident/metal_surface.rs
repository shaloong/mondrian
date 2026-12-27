//! A retained IOSurface reference. Render and submission owners govern pixel access.
use super::*;
use std::ptr::NonNull;

unsafe extern "C" {
    fn mondrian_ofx_metal_surface_layout(
        width: u32,
        height: u32,
        row_bytes: *mut usize,
        allocation_bytes: *mut usize,
    ) -> bool;
    fn mondrian_ofx_metal_surface_create(
        width: u32,
        height: u32,
        row_bytes: usize,
        allocation_bytes: usize,
    ) -> *mut c_void;
    fn mondrian_ofx_metal_surface_release(surface: *mut c_void);
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Layout {
    extent: mondrian_effects::EffectFrameExtent,
    row_bytes: usize,
    allocation_bytes: usize,
}

impl Layout {
    pub(super) fn plan(
        extent: mondrian_effects::EffectFrameExtent,
    ) -> Result<Self, OpenFxHostError> {
        let mut row_bytes = 0;
        let mut allocation_bytes = 0;
        // SAFETY: the native planner only writes the supplied size cells.
        let planned = unsafe {
            mondrian_ofx_metal_surface_layout(
                extent.width(),
                extent.height(),
                &mut row_bytes,
                &mut allocation_bytes,
            )
        };
        if !planned {
            return Err(invalid("Metal surface footprint overflows"));
        }
        Ok(Self { extent, row_bytes, allocation_bytes })
    }

    pub(super) fn allocation_bytes(self) -> usize {
        self.allocation_bytes
    }

    pub(super) fn acquire(self) -> Option<Surface> {
        // SAFETY: the native allocator verifies these dimensions and the
        // admitted physical footprint before returning a retained reference.
        let raw = unsafe {
            mondrian_ofx_metal_surface_create(
                self.extent.width(),
                self.extent.height(),
                self.row_bytes,
                self.allocation_bytes,
            )
        };
        // SAFETY: a non-null result transfers one retain from IOSurfaceCreate.
        unsafe { Surface::from_retained(raw) }
    }
}

#[derive(Debug)]
pub(crate) struct Surface(NonNull<c_void>);

// SAFETY: the owned CF retain can move across threads. This type exposes no
// mapped pixels; the Render receipt and renderer submission own access.
unsafe impl Send for Surface {}

impl Surface {
    /// A non-null pointer must transfer exactly one retain of an IOSurface.
    pub(super) unsafe fn from_retained(value: *mut c_void) -> Option<Self> {
        NonNull::new(value).map(Self)
    }

    pub(crate) fn into_raw(self) -> NonNull<c_void> {
        std::mem::ManuallyDrop::new(self).0
    }

    pub(crate) fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: this value owns one retained reference and cannot be cloned.
        unsafe { mondrian_ofx_metal_surface_release(self.0.as_ptr()) };
    }
}
