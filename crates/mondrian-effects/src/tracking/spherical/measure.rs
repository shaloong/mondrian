use super::{
    check,
    fit::{estimate, Pair},
    PointTrackingFrame, SphericalEvidence, TrackingError, BANDS, MIN_SUPPORT, SECTORS,
};
use crate::tracking::{
    bounds::MAX_POINTS,
    proxy::{appearance_change, corner, downsample},
    track_points, PointMatch, PointMatchMode, PointTrackingSettings,
};
use glam::DVec3;
use std::f64::consts::{PI, TAU};

pub(super) struct Panorama {
    frame: PointTrackingFrame,
    border: u32,
    width: u32,
    radius: u16,
}

impl Panorama {
    pub(super) fn new(
        frame: PointTrackingFrame,
        cancel: &mut impl FnMut() -> bool,
    ) -> Result<Self, TrackingError> {
        let proxy = downsample(frame, false, cancel)?;
        let (width, height) = (proxy.width(), proxy.height());
        let radius = (width / 18).max(height / 9).clamp(6, 20);
        // The backward search starts at the forward match. Provide two
        // complete search ranges, the template radius and a subpixel margin.
        let border = 2 * radius + 7;
        let stride = width + 2 * border;
        let mut pixels = Vec::with_capacity((stride * height * 4) as usize);
        for row in proxy.pixels().chunks_exact(width as usize) {
            check(cancel)?;
            for x in 0..stride {
                let index = (x as i32 - border as i32).rem_euclid(width as i32);
                pixels.extend_from_slice(&row[index as usize]);
            }
        }
        let frame = PointTrackingFrame::from_rgba_f32_controlled(stride, height, &pixels, cancel)?
            .with_working_space(proxy.working_space());
        Ok(Self { frame, border, width, radius: radius as u16 })
    }

    fn bearing(&self, position: [f32; 2]) -> DVec3 {
        let x = f64::from(position[0]) * f64::from(self.frame.width());
        let u = (x - f64::from(self.border)) / f64::from(self.width);
        let (sx, cx) = (TAU * (u - 0.5)).sin_cos();
        let (sy, cy) = (PI * (0.5 - f64::from(position[1]))).sin_cos();
        DVec3::new(cy * sx, sy, cy * cx)
    }

    fn select(&self, cancel: &mut impl FnMut() -> bool) -> Result<Vec<[f32; 2]>, TrackingError> {
        let (w, h) = (self.width as usize, self.frame.height() as usize);
        let stride = self.frame.width() as usize;
        let coeff = self.frame.working_space().luminance_coefficients();
        let mut seeds = Vec::with_capacity(SECTORS * BANDS);
        // Equal solid angles within +/-60 degrees. Near the poles a
        // translated square template no longer models a rotated patch.
        let latitude = |i| {
            let sine = (2. * i as f64 / BANDS as f64 - 1.) * (PI / 3.).sin();
            (h as f64 * (0.5 + sine.asin() / PI)).round() as usize
        };
        for band in 0..BANDS {
            check(cancel)?;
            let yr = latitude(band).max(6)..latitude(band + 1).min(h - 6);
            let dy = yr.len().div_ceil(9).max(1);
            for sector in 0..SECTORS {
                let xr = sector * w / SECTORS..(sector + 1) * w / SECTORS;
                let dx = xr.len().div_ceil(9).max(1);
                let mut best = None;
                let mut score = 1e-9;
                for y in yr.clone().step_by(dy) {
                    for x in xr.clone().step_by(dx) {
                        let column = x + self.border as usize;
                        let value = corner(&self.frame, y * stride + column, coeff);
                        if value > score {
                            score = value;
                            best = Some([
                                (column as f32 + 0.5) / stride as f32,
                                (y as f32 + 0.5) / h as f32,
                            ]);
                        }
                    }
                }
                seeds.extend(best);
            }
        }
        Ok(seeds)
    }

    pub(super) fn measure(
        &self,
        next: &Self,
        cancel: &mut impl FnMut() -> bool,
    ) -> Result<SphericalEvidence, TrackingError> {
        let seeds = self.select(cancel)?;
        let settings = PointTrackingSettings {
            search_radius: self.radius,
            mode: PointMatchMode::Luminance,
        };
        let mut pairs = Vec::with_capacity(seeds.len());
        if seeds.len() >= MIN_SUPPORT {
            let repeated = self.frame == next.frame;
            for batch in seeds.chunks(MAX_POINTS) {
                let matches =
                    track_points(&self.frame, &next.frame, batch, settings, &mut *cancel)?;
                for (&uv, observation) in batch.iter().zip(matches) {
                    let PointMatch::Tracked { position, confidence, round_trip_error_px } =
                        observation
                    else {
                        continue;
                    };
                    if confidence < 0.55 {
                        continue;
                    }
                    let from = self.bearing(uv);
                    pairs.push(Pair {
                        from,
                        to: if repeated {
                            from
                        } else {
                            next.bearing(position)
                        },
                        weight: f64::from(confidence)
                            / (1. + f64::from(round_trip_error_px).powi(2)),
                    });
                }
            }
        }
        if pairs.len() < MIN_SUPPORT || pairs.len() * 3 < seeds.len() {
            let cut = appearance_change(&self.frame, &next.frame)
                || (seeds.len() >= 12 && 6 * pairs.len() < seeds.len());
            return Ok(if cut {
                SphericalEvidence::Cut
            } else {
                SphericalEvidence::Insufficient
            });
        }
        let resolution = (TAU / f64::from(self.width)).max(PI / f64::from(self.frame.height()));
        estimate(&pairs, resolution, cancel)
    }
}
