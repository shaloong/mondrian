//! Fit sampled working colors to one circular hue arc and two bands.
//! The edited bounds describe the full-strength core before invert and matte
//! refinement. Softness is retained. A subtraction keeps one contiguous core.
use super::{dot, rgb_hue_saturation, tone_map_positive, WorkingColorSpace};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeEdit {
    Replace,
    Include,
    Exclude,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HueRange {
    pub center: f32,
    pub width: f32,
    pub softness: f32,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    pub low: f32,
    pub high: f32,
    pub softness: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Selection {
    pub hue: Option<HueRange>,
    pub saturation: Option<Band>,
    pub luminance: Option<Band>,
}

// Unit coordinates, unwrapped around the existing arc's lower edge.
#[derive(Clone, Copy)]
struct Axis {
    start: f32,
    span: f32,
    soft: f32,
    cyclic: bool,
}

impl From<Band> for Axis {
    fn from(b: Band) -> Self {
        Self {
            start: b.low.min(b.high),
            span: (b.high - b.low).abs(),
            soft: b.softness,
            cyclic: false,
        }
    }
}

const MARGIN: f32 = 1e-5;

impl Axis {
    fn offset(self, x: f32) -> f32 {
        if self.cyclic {
            (x - self.start).rem_euclid(1.)
        } else {
            x - self.start
        }
    }

    fn covers(self, x: f32) -> bool {
        let offset = self.offset(x);
        (offset >= -self.soft && offset <= self.span + self.soft)
            || (self.cyclic && offset >= 1. - self.soft)
    }

    fn fit(self, mut points: Vec<f32>, replace: bool) -> Self {
        // On a circle the complement of the largest empty gap is the
        // shortest arc. During extension the existing core is occupied.
        // A single pick gets half the feather as a useful initial radius.
        let pad = (self.soft * 0.5).max(MARGIN);
        if self.cyclic {
            let start = if replace { points[0] } else { self.start };
            let occupied = if replace { 0. } else { self.span };
            for p in &mut points {
                *p = (*p - start).rem_euclid(1.);
            }
            points.retain(|&p| p > occupied && p < 1.);
            if !replace && points.is_empty() {
                return self;
            }
            points.extend([occupied, 1.]);
            points.sort_unstable_by(f32::total_cmp);
            let gap = points
                .windows(2)
                .max_by(|a, b| (a[1] - a[0]).total_cmp(&(b[1] - b[0])))
                .unwrap();
            let radius = if replace { pad } else { MARGIN };
            let span = (1. - (gap[1] - gap[0]) + 2. * radius).min(1.);
            Self {
                start: (start + gap[1] - radius).rem_euclid(1.),
                span,
                ..self
            }
        } else {
            let mut lo = points.iter().copied().fold(1., f32::min);
            let mut hi = points.into_iter().fold(0., f32::max);
            if replace {
                lo = (lo - pad).max(0.);
                hi = (hi + pad).min(1.);
            } else {
                lo = if lo < self.start {
                    (lo - MARGIN).max(0.)
                } else {
                    self.start
                };
                hi = if hi > self.start + self.span {
                    (hi + MARGIN).min(1.)
                } else {
                    self.start + self.span
                };
            }
            Self { start: lo, span: hi - lo, ..self }
        }
    }

    fn subtract(self, mut points: Vec<f32>) -> Option<Self> {
        let guard = self.soft + MARGIN;
        let full = self.cyclic && self.span >= 1.;
        for p in &mut points {
            *p = self.offset(*p);
        }
        if full {
            points.sort_unstable_by(f32::total_cmp);
            points.push(points[0] + 1.);
        } else {
            if self.cyclic {
                let count = points.len();
                for i in 0..count {
                    let p = points[i];
                    if p >= 1. - guard {
                        points.push(p - 1.);
                    }
                    if p <= guard {
                        points.push(p + 1.);
                    }
                }
            }
            points.retain(|&p| p >= -guard && p <= self.span + guard);
            points.extend([-guard, self.span + guard]);
            points.sort_unstable_by(f32::total_cmp);
        }
        let gap = points.windows(2).max_by(|a, b| (a[1] - a[0]).total_cmp(&(b[1] - b[0])))?;
        let span = gap[1] - gap[0] - 2. * guard;
        (span > MARGIN).then_some(Self { start: self.start + gap[0] + guard, span, ..self })
    }
}

impl Selection {
    /// Fit every enabled channel, or shrink the least destructive single
    /// channel that rejects the sampled colors including its soft edges.
    pub fn edited(
        self,
        operation: RangeEdit,
        colors: &[[f32; 3]],
        space: WorkingColorSpace,
    ) -> Result<Self, &'static str> {
        if self.hue.is_some_and(|h| {
            !(0.0..=360.).contains(&h.center)
                || !(0.0..=360.).contains(&h.width)
                || !(0.0..=180.).contains(&h.softness)
        }) || [self.saturation, self.luminance]
            .into_iter()
            .flatten()
            .any(|b| [b.low, b.high, b.softness].iter().any(|v| !(0.0..=1.).contains(v)))
        {
            return Err("invalid HSL range");
        }
        let mut axes = [
            self.hue.map(|h| Axis {
                start: ((h.center - h.width * 0.5) / 360.).rem_euclid(1.),
                span: h.width / 360.,
                soft: h.softness / 360.,
                cyclic: true,
            }),
            self.saturation.map(Axis::from),
            self.luminance.map(Axis::from),
        ];
        if axes.iter().all(Option::is_none) || colors.is_empty() {
            return Err("no enabled selection channel or valid sample");
        }
        let coefficients = space.luminance_coefficients();
        let mut samples = Vec::with_capacity(colors.len());
        for rgb in colors {
            if !rgb.iter().all(|v| v.is_finite()) {
                return Err("nonfinite color sample");
            }
            let positive = rgb.map(|v| v.max(0.));
            let (h, s) = rgb_hue_saturation(positive);
            if self.hue.is_some() && s <= f32::EPSILON {
                continue;
            }
            let l = tone_map_positive(dot(positive, coefficients));
            if !l.is_finite() {
                return Err("invalid luminance sample");
            }
            let point = [h, s, l];
            if operation != RangeEdit::Exclude
                || axes.iter().zip(point).all(|(axis, x)| axis.is_none_or(|a| a.covers(x)))
            {
                samples.push(point);
            }
        }
        if samples.is_empty() {
            if operation == RangeEdit::Exclude {
                return Ok(self);
            }
            return Err("neutral pixel has no hue");
        }
        let values = |index: usize| samples.iter().map(|p| p[index]).collect::<Vec<f32>>();
        let original = axes;
        if operation == RangeEdit::Exclude {
            let (index, _, axis) = axes
                .iter()
                .enumerate()
                .filter_map(|(i, &axis)| {
                    let axis = axis?;
                    let next = axis.subtract(values(i))?;
                    Some((i, next.span / axis.span, next))
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .ok_or("cannot exclude samples without removing the entire selection")?;
            axes[index] = Some(axis);
        } else {
            for (i, axis) in axes.iter_mut().enumerate() {
                if let Some(a) = axis {
                    *a = a.fit(values(i), operation == RangeEdit::Replace);
                }
            }
        }
        let mut result = self;
        if let (Some(before), Some(after), Some(h)) = (original[0], axes[0], result.hue.as_mut())
            && (before.start != after.start || before.span != after.span)
        {
            h.center = (after.start + after.span * 0.5).rem_euclid(1.) * 360.;
            if operation == RangeEdit::Replace && samples.len() == 1 {
                h.center = samples[0][0] * 360.;
            }
            h.width = after.span * 360.;
        }
        for (i, band) in [
            (1, result.saturation.as_mut()),
            (2, result.luminance.as_mut()),
        ] {
            if let (Some(before), Some(after), Some(b)) = (original[i], axes[i], band)
                && (before.start != after.start || before.span != after.span)
            {
                let low = after.start.clamp(0., 1.);
                let high = (after.start + after.span).clamp(0., 1.);
                (b.low, b.high) = if b.low > b.high {
                    (high, low)
                } else {
                    (low, high)
                };
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{PreparedQualifierKeyer, QualifierKeyerOptions};
    use super::*;
    const WS: WorkingColorSpace = WorkingColorSpace::LinearRec709;
    fn hue() -> Selection {
        Selection {
            hue: Some(HueRange { center: 120., width: 80., softness: 10. }),
            saturation: None,
            luminance: None,
        }
    }
    fn matte(selection: Selection, rgb: [f32; 3]) -> f32 {
        let h = selection.hue.unwrap();
        PreparedQualifierKeyer::new(
            QualifierKeyerOptions {
                hue_center_degrees: h.center,
                hue_width_degrees: h.width,
                hue_softness_degrees: h.softness,
                use_saturation: false,
                use_luminance: false,
                ..Default::default()
            },
            WS,
        )
        .unwrap()
        .raw_matte(rgb)
    }
    #[test]
    fn qualifier_sampling_crosses_the_red_seam_and_excludes_a_feathered_edge() {
        let red = [[1., 0., 0.1], [1., 0.1, 0.]];
        let green = [0., 1., 0.];
        let fit = hue().edited(RangeEdit::Replace, &red, WS).unwrap();
        assert!(fit.hue.unwrap().width < 25.);
        for rgb in red {
            assert_eq!(matte(fit, rgb), 1.)
        }
        assert_eq!(matte(fit, green), 0.);
        let extended = fit.edited(RangeEdit::Include, &[green], WS).unwrap();
        assert_eq!(matte(extended, green), 1.);
        let narrowed = extended.edited(RangeEdit::Exclude, &[green], WS).unwrap();
        assert_eq!(matte(narrowed, green), 0.);
        for rgb in red {
            assert_eq!(matte(narrowed, rgb), 1.)
        }
        assert_eq!(
            narrowed.edited(RangeEdit::Exclude, &[green], WS).unwrap(),
            narrowed
        );
    }

    #[test]
    fn qualifier_sampling_neutral_hdr_and_reversed_bands_use_processor_coordinates() {
        let gray = [[2.; 3]];
        assert!(hue().edited(RangeEdit::Replace, &gray, WS).is_err());
        let selection = Selection {
            hue: None,
            saturation: Some(Band { low: 1., high: 0., softness: 0.1 }),
            luminance: Some(Band { low: 0., high: 1., softness: 0.1 }),
        };
        let fit = selection.edited(RangeEdit::Replace, &gray, WS).unwrap();
        let sat = fit.saturation.unwrap();
        assert!(sat.low > sat.high && sat.high == 0.);
        let l = fit.luminance.unwrap();
        assert!(((l.low + l.high) * 0.5 - 2. / 3.).abs() < 1e-5);
        assert!(selection.edited(RangeEdit::Replace, &[[f32::NAN; 3]], WS).is_err());
    }

    #[test]
    fn qualifier_sampling_full_circle_subtraction_can_span_zero() {
        let full = Selection {
            hue: Some(HueRange { center: 0., width: 360., softness: 10. }),
            ..hue()
        };
        let cut = full.edited(RangeEdit::Exclude, &[[0., 1., 1.]], WS).unwrap();
        assert_eq!(matte(cut, [0., 1., 1.]), 0.);
        assert_eq!(matte(cut, [1., 0., 0.]), 1.);
    }
}
