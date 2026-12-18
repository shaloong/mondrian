//! Native parameter backgrounds are a read-only raster from a published effect frame.

use super::{NativeFeedback, NativeSession};
use mondrian_effects::EffectProcessorFeedbackSnapshot;
use serde::{Deserialize, Serialize};
use std::ffi::{c_char, c_int, c_void};

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFxParametricBackgroundView {
    pub bounds: [f64; 4],
    pub width: u32,
    pub height: u32,
}

impl OpenFxParametricBackgroundView {
    pub(crate) const MAX_EXTENT: u32 = 2048;

    pub(super) fn byte_len(self) -> Option<usize> {
        let [x0, y0, x1, y1] = self.bounds;
        (self.bounds.iter().all(|value| value.is_finite())
            && x0 < x1
            && y0 < y1
            && (x1 - x0).is_finite()
            && (y1 - y0).is_finite()
            && (1..=Self::MAX_EXTENT).contains(&self.width)
            && (1..=Self::MAX_EXTENT).contains(&self.height))
        .then(|| self.width as usize * self.height as usize * 4)
    }
}

#[derive(Debug)]
pub enum OpenFxParametricRaster {
    Drawn { rgba: Vec<u8>, redraw: bool },
    Refused { status: i32 },
    Stale,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum BackgroundStatus {
    Drawn { redraw: bool },
    Refused { status: i32 },
    Stale,
}

unsafe extern "C" {
    fn mondrian_openfx_session_draw_parametric_background(
        session: *mut c_void,
        name: *const c_char,
        name_bytes: usize,
        view: *const OpenFxParametricBackgroundView,
        rgba: *mut u8,
        bytes: usize,
        redraw: *mut c_int,
        feedback: *mut NativeFeedback,
        reported: *mut c_int,
    ) -> c_int;
}

impl NativeSession {
    pub(super) fn draw_parametric_background(
        &mut self,
        name: &str,
        view: &OpenFxParametricBackgroundView,
        rgba: &mut [u8],
    ) -> Result<(BackgroundStatus, Option<EffectProcessorFeedbackSnapshot>), c_int> {
        let mut redraw = 0;
        let mut reported = 0;
        // SAFETY: the session is on its owner thread. The name, view,
        // writable mapping and feedback pointers live through this serial call.
        let status = unsafe {
            mondrian_openfx_session_draw_parametric_background(
                self.handle.as_ptr(),
                name.as_ptr().cast(),
                name.len(),
                view,
                rgba.as_mut_ptr(),
                rgba.len(),
                &mut redraw,
                &raw mut self.report.feedback,
                &mut reported,
            )
        };
        let feedback = match reported {
            0 => None,
            1 => Some(self.report.feedback.decode()?),
            _ => return Err(6),
        };
        let status = if status == 0 {
            BackgroundStatus::Drawn { redraw: redraw != 0 }
        } else {
            BackgroundStatus::Refused { status }
        };
        Ok((status, feedback))
    }
}
