//! Independent, ordered point observations. Analysis pixels are straight
//! working RGB; only samples with positive coverage carry matching evidence.
mod detect;
mod search;
#[cfg(test)]
mod tests;

use super::{
    bounds::{MAX_POINTS, MIN_EDGE},
    TrackingError,
};
pub use detect::select_tracking_points;
pub(super) use detect::{select_camera_points, select_for_motion};
use glam::{IVec2, Vec2, Vec4};
use mondrian_core::{ColorFrameAlpha, WorkingColorSpace, WorkingRgbaF32Frame};
use serde::{Deserialize, Serialize};

const PATCH: i32 = 6;

/// A complete analysis raster. The working-space label describes the
/// supplied samples, it does not apply an additional transfer or conversion.
#[derive(Debug, Clone, PartialEq)]
pub struct PointTrackingFrame {
    width: u32,
    height: u32,
    rgba: Vec<[f32; 4]>,
    space: WorkingColorSpace,
}

impl PointTrackingFrame {
    /// Import normalized byte channels without changing their color encoding.
    pub fn from_rgba8(width: u32, height: u32, rgba: &[u8]) -> Result<Self, TrackingError> {
        Self::from_rgba8_controlled(width, height, rgba, || false)
    }

    /// Check cancellation before allocating, every 4096 pixels and at publication.
    pub fn from_rgba8_controlled(
        width: u32,
        height: u32,
        rgba: &[u8],
        canceled: impl FnMut() -> bool,
    ) -> Result<Self, TrackingError> {
        Self::convert(width, height, rgba, |v| f32::from(v) / 255., canceled)
    }

    /// Import independent Float32 RGB, including negative and extended range values.
    pub fn from_rgba_f32(width: u32, height: u32, rgba: &[f32]) -> Result<Self, TrackingError> {
        Self::from_rgba_f32_controlled(width, height, rgba, || false)
    }

    /// As above, with cooperative cancellation throughout the import.
    pub fn from_rgba_f32_controlled(
        width: u32,
        height: u32,
        rgba: &[f32],
        canceled: impl FnMut() -> bool,
    ) -> Result<Self, TrackingError> {
        Self::convert(width, height, rgba, |v| v, canceled)
    }

    /// Consume a decoded working raster without another full-frame allocation.
    /// Association is resolved once in place. Invalid or emissive zero-alpha
    /// samples reject the import instead of creating false feature evidence.
    pub fn from_working_frame(
        mut frame: WorkingRgbaF32Frame,
        mut canceled: impl FnMut() -> bool,
    ) -> Result<Self, TrackingError> {
        check(&mut canceled)?;
        if Self::pixel_count(frame.width, frame.height)? != frame.data.len() {
            return Err(TrackingError::InvalidFrameExtent);
        }
        let target = ColorFrameAlpha::StraightCoverage;
        for block in frame.data.chunks_mut(4096) {
            check(&mut canceled)?;
            if frame.alpha == target && target.admits_rgba_f32(block) {
                continue;
            }
            for pixel in block {
                *pixel =
                    crate::convert_alpha_sample(*pixel, frame.alpha, target).map_err(|error| {
                        if pixel.iter().all(|v| v.is_finite()) {
                            TrackingError::InvalidFrameAlpha(error.to_string())
                        } else {
                            TrackingError::NonFiniteFrame
                        }
                    })?;
            }
        }
        check(&mut canceled)?;
        Ok(Self {
            width: frame.width,
            height: frame.height,
            rgba: frame.data,
            space: frame.color_space,
        })
    }

    fn pixel_count(width: u32, height: u32) -> Result<usize, TrackingError> {
        if width.min(height) < MIN_EDGE || width.max(height) > i32::MAX as u32 / 2 {
            return Err(TrackingError::InvalidFrameExtent);
        }
        (width as usize)
            .checked_mul(height as usize)
            .ok_or(TrackingError::InvalidFrameExtent)
    }

    fn convert<T: Copy>(
        width: u32,
        height: u32,
        rgba: &[T],
        channel: impl Fn(T) -> f32,
        mut canceled: impl FnMut() -> bool,
    ) -> Result<Self, TrackingError> {
        check(&mut canceled)?;
        let count = Self::pixel_count(width, height)?;
        if count.checked_mul(4) != Some(rgba.len()) {
            return Err(TrackingError::InvalidFrameExtent);
        }
        let mut data = Vec::new();
        data.try_reserve_exact(count).map_err(|_| TrackingError::InvalidFrameExtent)?;
        for block in rgba.chunks(4 * 4096) {
            check(&mut canceled)?;
            for lanes in block.chunks_exact(4) {
                let pixel = std::array::from_fn(|i| channel(lanes[i]));
                if !pixel.into_iter().all(f32::is_finite) {
                    return Err(TrackingError::NonFiniteFrame);
                }
                data.push(pixel);
            }
        }
        check(&mut canceled)?;
        Ok(Self {
            width,
            height,
            rgba: data,
            space: WorkingColorSpace::LinearRec709,
        })
    }

    /// Declare primaries before feature extraction. Both frames must agree.
    #[must_use]
    pub fn with_working_space(mut self, space: WorkingColorSpace) -> Self {
        self.space = space;
        self
    }
    pub const fn width(&self) -> u32 {
        self.width
    }
    pub const fn height(&self) -> u32 {
        self.height
    }
    pub const fn working_space(&self) -> WorkingColorSpace {
        self.space
    }
    pub fn pixels(&self) -> &[[f32; 4]] {
        &self.rgba
    }

    fn size(&self) -> IVec2 {
        IVec2::new(self.width as i32, self.height as i32)
    }
    fn covered(&self, p: IVec2) -> bool {
        self.pixel(p)[3] > 0.
    }
    fn pixel(&self, p: IVec2) -> [f32; 4] {
        self.rgba[p.y as usize * self.width as usize + p.x as usize]
    }
    fn contains_patch(&self, p: IVec2) -> bool {
        p.min_element() >= PATCH && (self.size() - p).min_element() > PATCH
    }
}

/// Channel representation used for both feature initialization and matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PointMatchMode {
    #[default]
    FullPixel,
    Luminance,
    Chroma,
}

/// Settings apply in actual analysis pixels, independently of mask tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointTrackingSettings {
    pub search_radius: u16,
    pub mode: PointMatchMode,
}
impl Default for PointTrackingSettings {
    fn default() -> Self {
        Self { search_radius: 40, mode: PointMatchMode::FullPixel }
    }
}
impl PointTrackingSettings {
    pub fn validate(&self) -> Result<(), TrackingError> {
        if (4..=200).contains(&self.search_radius) {
            Ok(())
        } else {
            Err(TrackingError::InvalidSettings(
                "point search_radius must be within 4..=200".into(),
            ))
        }
    }
}

/// An absent observation. No tracking failure silently becomes a zero displacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointLoss {
    OutOfBounds,
    InsufficientTexture,
    Occluded,
    Ambiguous,
    LowConfidence,
    Inconsistent,
}

/// Output slot corresponding to one input point in the caller's original order.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointMatch {
    Tracked {
        /// Normalized image coordinates; the first center is (0.5/W, 0.5/H).
        position: [f32; 2],
        /// Correlation, peak separation and round-trip consistency in `[0, 1]`.
        confidence: f32,
        /// Euclidean residual in analysis pixels.
        round_trip_error_px: f32,
    },
    Lost(PointLoss),
}

fn check(canceled: &mut impl FnMut() -> bool) -> Result<(), TrackingError> {
    if canceled() {
        Err(TrackingError::Canceled)
    } else {
        Ok(())
    }
}

fn validate_count(n: usize) -> Result<(), TrackingError> {
    if !(1..=MAX_POINTS).contains(&n) {
        return Err(TrackingError::InvalidSettings(
            "point count must be within 1..=10".into(),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Channels {
    mode: PointMatchMode,
    luma: [f32; 3],
}
impl Channels {
    fn new(frame: &PointTrackingFrame, mode: PointMatchMode) -> Self {
        Self { mode, luma: frame.space.luminance_coefficients() }
    }
    // W is validity, never a color component. Restrict only values whose
    // squared moment could exhaust Float32, retaining the chromatic ratios.
    fn read(self, rgba: [f32; 4]) -> Vec4 {
        let [mut r, mut g, mut b, a] = rgba;
        if a <= 0. {
            return Vec4::ZERO;
        }
        let peak = r.abs().max(g.abs()).max(b.abs());
        if peak > 1e15 {
            let factor = 1e15 / peak;
            r *= factor;
            g *= factor;
            b *= factor;
        }
        let [kr, kg, kb] = self.luma;
        match self.mode {
            PointMatchMode::FullPixel => Vec4::new(r, g, b, 1.),
            PointMatchMode::Luminance => Vec4::new((r * kr + g * kg) + b * kb, 0., 0., 1.),
            PointMatchMode::Chroma => {
                // Form R-Y and B-Y in the green-relative basis so a neutral
                // HDR ramp produces exactly zero chromatic evidence.
                let y_g = (r - g) * kr + (b - g) * kb;
                Vec4::new((r - g) - y_g, (b - g) - y_g, 0., 1.)
            }
        }
    }
}

/// Track one to ten normalized feature locations between two registered
/// analysis frames. A missing or ambiguous point does not invalidate its
/// siblings. Invalid input and cancellation reject the entire batch.
pub fn track_points(
    reference: &PointTrackingFrame,
    candidate: &PointTrackingFrame,
    points: &[[f32; 2]],
    settings: PointTrackingSettings,
    mut canceled: impl FnMut() -> bool,
) -> Result<Vec<PointMatch>, TrackingError> {
    check(&mut canceled)?;
    validate_count(points.len())?;
    settings.validate()?;
    if reference.size() != candidate.size() {
        return Err(TrackingError::FrameExtentMismatch);
    }
    if reference.space != candidate.space {
        return Err(TrackingError::InvalidSettings(
            "point frames must share a working color space".into(),
        ));
    }
    if !points.iter().flatten().all(|x| x.is_finite()) {
        return Err(TrackingError::InvalidRegion);
    }
    let channels = Channels::new(reference, settings.mode);
    let mut workspace = search::Workspace::default();
    let mut observations = Vec::with_capacity(points.len());
    for &point in points {
        check(&mut canceled)?;
        observations.push(workspace.track(
            reference,
            candidate,
            Vec2::from_array(point),
            channels,
            settings.search_radius,
            &mut canceled,
        )?);
    }
    check(&mut canceled)?;
    Ok(observations)
}
