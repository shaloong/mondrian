//! Geometry and color helpers for Timeline painting.

use mondrian_core::Color;
use mondrian_ui_core::types::Rect;
use mondrian_ui_theme::colors::ColorTokens;

use super::WaveformDisplay;

/// Visible columns retain their position in the complete clip envelope.
/// The cost of resampling and drawing depends only on the viewport width.
#[derive(Clone, Copy)]
pub(super) struct WaveformColumns {
    pub(super) inner: Rect,
    first: f64,
    total: f64,
    pub(super) count: usize,
}

impl WaveformColumns {
    pub(super) fn visible(rect: Rect, viewport: Rect, mode: WaveformDisplay) -> Option<Self> {
        let vpad = match mode {
            WaveformDisplay::BottomAligned => 2.0,
            WaveformDisplay::Centered => (rect.height * 0.24).min(10.0),
        };
        let inner = rect.inset(6.0, vpad);
        let visible = inner.intersection(&viewport);
        if inner.width <= 2.0
            || inner.height <= 4.0
            || visible.width <= 0.0
            || visible.height <= 0.0
            || !inner.x.is_finite()
            || !inner.width.is_finite()
            || !visible.width.is_finite()
        {
            return None;
        }
        let total = f64::from(inner.width).floor();
        let offset = f64::from(visible.x) - f64::from(inner.x);
        let first = offset.floor().clamp(0.0, total);
        let end = (offset + f64::from(visible.width)).ceil().clamp(first, total);
        // Even near the numeric limit of frame-to-layout conversion, rounding
        // the two offsets must not expand work beyond the viewport.
        let count = (end - first).min(f64::from(visible.width).ceil() + 1.0) as usize;
        (count != 0).then_some(Self { inner, first, total, count })
    }

    pub(super) fn x(self, index: usize) -> f32 {
        (f64::from(self.inner.x) + self.first + index as f64 + 0.5) as f32
    }

    pub(super) fn source_interval(self, start: f64, end: f64) -> (f64, f64) {
        let duration = end - start;
        (
            start + duration * (self.first / self.total),
            start + duration * ((self.first + self.count as f64) / self.total),
        )
    }

    pub(super) fn full_clip_peak(self, peaks: &[f32], index: usize) -> f32 {
        let fraction = (self.first + index as f64) / self.total;
        peaks[(fraction * peaks.len() as f64).floor().min((peaks.len() - 1) as f64) as usize]
    }
}

pub(super) fn navigator_body_color(colors: &ColorTokens, hovered: bool, active: bool) -> Color {
    if active {
        colors.timeline_navigator_body_active
    } else if hovered {
        colors.timeline_navigator_body_hover
    } else {
        colors.timeline_navigator_body
    }
}

pub(super) fn navigator_handle_color(colors: &ColorTokens, hovered: bool, active: bool) -> Color {
    if active {
        colors.timeline_navigator_handle_active
    } else if hovered {
        colors.timeline_navigator_handle_hover
    } else {
        colors.timeline_navigator_handle
    }
}
