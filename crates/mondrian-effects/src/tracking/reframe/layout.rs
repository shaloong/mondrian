//! Bounded random-access layout. The analysis remains reusable after a change
//! of delivery ratio, pixel interpretation, smoothing or zoom ceiling.
use super::{invalid, ReframeAnalysis, ReframeSample, TimelineTime, TrackingError};
use glam::{DVec2, DVec4};
use mondrian_core::ResolvedPictureGeometry;
use serde::{Deserialize, Serialize};

/// Target width divided by height in physical display space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReframeAspect {
    /// Current sequence's display ratio.
    #[default]
    Sequence,
    /// Square frame.
    Square,
    /// Vertical 4:5 frame.
    Portrait4x5,
    /// Vertical 9:16 frame.
    Portrait9x16,
    /// Horizontal 16:9 frame.
    Landscape16x9,
    /// Explicit positive display ratio.
    Custom(f64),
}

impl ReframeAspect {
    /// Resolve the selected aspect, requiring a sequence ratio only if inherited.
    pub fn resolve(self, sequence_aspect: f64) -> Result<f64, TrackingError> {
        let ratio = match self {
            Self::Sequence => sequence_aspect,
            Self::Square => 1.,
            Self::Portrait4x5 => 4. / 5.,
            Self::Portrait9x16 => 9. / 16.,
            Self::Landscape16x9 => 16. / 9.,
            Self::Custom(value) => value,
        };
        if !ratio.is_finite() || ratio <= 0. {
            return Err(invalid("invalid reframe aspect ratio"));
        }
        Ok(ratio)
    }
}

/// Presentation controls that do not alter the measured path.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReframeLayout {
    /// Desired output frame.
    pub aspect: ReframeAspect,
    /// Temporal smoothing strength from 0 to 100.
    pub smoothing: f32,
    /// Maximum zoom relative to the largest inscribed crop, from 100 to 300.
    pub max_zoom_percent: f32,
}
impl Default for ReframeLayout {
    fn default() -> Self {
        Self {
            aspect: ReframeAspect::Sequence,
            smoothing: 50.,
            max_zoom_percent: 150.,
        }
    }
}

/// A crop wholly inside the interpreted display picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReframeCrop {
    /// Normalized center after orientation and sample-aspect correction.
    pub center: [f64; 2],
    /// Normalized width and height after orientation and sample-aspect correction.
    pub extent: [f64; 2],
    /// Linear zoom ratio. One is the largest inscribed target frame.
    pub zoom: f64,
}

fn bounds(row: &ReframeSample) -> DVec4 {
    DVec4::new(
        row.center[0].into(),
        row.center[1].into(),
        row.extent[0].into(),
        row.extent[1].into(),
    )
}

/// Weighted local linear regression in exact relative time. Subtracting the
/// sample time before projecting to floating point also handles long timelines.
/// A triangular kernel in seconds preserves steady pans at shot endpoints.
fn smooth(rows: &[ReframeSample], index: usize, strength: f32) -> DVec4 {
    let row = &rows[index];
    if strength == 0. {
        return bounds(row);
    }
    let window = 1.2 * f64::from(strength) / 100.;
    let mut w = 0.;
    let mut x = 0.;
    let mut xx = 0.;
    let mut y = DVec4::ZERO;
    let mut xy = DVec4::ZERO;
    let mut min = DVec4::splat(f64::INFINITY);
    let mut max = DVec4::splat(f64::NEG_INFINITY);
    let mut add = |other: &ReframeSample| {
        let t = other.time.distance_from_f64(row.time) / window;
        if t.abs() >= 1. {
            return false;
        }
        let weight = (1. - t.abs()) * f64::from(other.confidence);
        if weight > 0. {
            let b = bounds(other);
            w += weight;
            x += weight * t;
            xx += weight * t * t;
            y += b * weight;
            xy += b * (weight * t);
            min = min.min(b);
            max = max.max(b);
        }
        true
    };
    add(row);
    for i in (index.saturating_sub(64)..index).rev() {
        if rows[i + 1].cut_before || !add(&rows[i]) {
            break;
        }
    }
    for other in rows[index + 1..].iter().take(64) {
        if other.cut_before || !add(other) {
            break;
        }
    }
    if w <= 0. {
        return bounds(row);
    }
    let det = w * xx - x * x;
    let fit = if det <= 1e-10 * w * xx {
        y / w
    } else {
        (y * xx - xy * x) / det
    };
    fit.clamp(min, max)
}

impl ReframeAnalysis {
    /// Evaluate at arbitrary clip-local author time. Nearest endpoints hold
    /// outside the measured range. A cut takes effect exactly at its right
    /// sample. At most two bounded smoothing windows are visited after lookup.
    pub fn crop_at(
        &self,
        time: TimelineTime,
        picture: ResolvedPictureGeometry,
        sequence_aspect: f64,
        layout: ReframeLayout,
    ) -> Result<ReframeCrop, TrackingError> {
        if !(0.0..=100.).contains(&layout.smoothing)
            || !(100.0..=300.).contains(&layout.max_zoom_percent)
        {
            return Err(invalid("invalid reframe smoothing or zoom limit"));
        }
        let ratio = layout.aspect.resolve(sequence_aspect)? / picture.display_aspect_ratio();
        let base = DVec2::new(ratio.min(1.), ratio.recip().min(1.));
        if !ratio.is_finite() || base.min_element() <= 0. {
            return Err(invalid("unrepresentable crop extent"));
        }
        let rows = self.samples();
        let sample = |index| smooth(rows, index, layout.smoothing);
        let region = match rows.binary_search_by_key(&time, |s| s.time) {
            Ok(i) => sample(i),
            Err(0) => sample(0),
            Err(i) if i == rows.len() || rows[i].cut_before => sample(i - 1),
            Err(i) => {
                let start = rows[i - 1].time;
                let t = time.distance_from_f64(start) / rows[i].time.distance_from_f64(start);
                sample(i - 1).lerp(sample(i), t.clamp(0., 1.))
            }
        };
        let (subject, size) = display_region(region, picture);
        let zoom = (base / (size * 1.35))
            .min_element()
            .clamp(1., f64::from(layout.max_zoom_percent) / 100.);
        let extent = base / zoom;
        if extent.min_element() <= 0. {
            return Err(invalid("unrepresentable zoomed crop"));
        }
        let half = extent * 0.5;
        let center = subject.clamp(half, DVec2::ONE - half);
        Ok(ReframeCrop {
            center: center.to_array(),
            extent: extent.to_array(),
            zoom,
        })
    }
}

fn display_region(region: DVec4, picture: ResolvedPictureGeometry) -> (DVec2, DVec2) {
    // Normalizing the existing cardinal placement affine removes pixel shape
    // and leaves exact signed permutations and offsets. The display ratio
    // still includes SAR, so non-square pictures keep the requested framing.
    let encoded = picture.encoded_resolution();
    let [w, h] = picture.display_extent();
    let [a, b, tx, c, d, ty] = picture.source_to_display_affine().map(f64::from);
    let x = DVec2::new(a / w, c / h) * f64::from(encoded.width);
    let y = DVec2::new(b / w, d / h) * f64::from(encoded.height);
    let offset = DVec2::new(tx / w, ty / h).round();
    let (x, y) = (x.round(), y.round());
    let center = x * region.x + y * region.y + offset;
    let extent = x.abs() * region.z + y.abs() * region.w;
    (center, extent)
}
