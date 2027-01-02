//! A bounded image contour pass shared by the particle renderers. The
//! normalized topology grid is independent of output size, sampling and
//! wave count. Contours are ordered by their first east-going top edge.

use super::{wave_paths::PathSpan, ParticleError, WavePaths};
use crate::{
    picture_sampling::{affine, sample},
    AuxiliaryFloatFrame,
};
use glam::{IVec2, Vec2};
use std::hash::{Hash, Hasher};

/// Number of scalar samples on either analysis axis.
pub const GRID: usize = 96;
/// Number of equal-length samples on the selected contour.
pub const EDGES: usize = 128;
const AREA: usize = GRID * GRID;
/// Two scalar planes, flags and at most four boundary steps per texel.
pub const WORK_BYTES: u64 = (7 * AREA * size_of::<u32>()) as u64;
pub(super) const CPU_WORK_BYTES: usize = AREA
    * (2 * size_of::<u32>() + size_of::<bool>() + 4 * size_of::<Vec2>())
    + EDGES * size_of::<[f32; 4]>();

/// Current source analysis controls shared by all live wave records.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageContour {
    pub(crate) channel: u32,
    pub(crate) center: [f32; 2],
    pub(crate) threshold: f32,
    pub(crate) blur: f32,
    pub(crate) tolerance: f32,
    pub(crate) invert: bool,
    pub(crate) ordinal: u32,
    pub(crate) luma: [f32; 3],
}

impl Hash for ImageContour {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.channel.hash(state);
        self.invert.hash(state);
        self.ordinal.hash(state);
        for v in [self.threshold, self.blur, self.tolerance]
            .into_iter()
            .chain(self.center)
            .chain(self.luma)
        {
            (if v == 0. { 0 } else { v.to_bits() }).hash(state);
        }
    }
}

impl WavePaths {
    pub(crate) fn image(count: usize, settings: ImageContour) -> Result<Self, ParticleError> {
        let mut paths = Self {
            image: Some(settings),
            max_cost: EDGES,
            ..Self::default()
        };
        paths.spans.try_reserve_exact(count).map_err(|_| ParticleError::Allocation)?;
        paths.spans.resize(count, PathSpan { range: [0, EDGES as u32], band: [0., 1.] });
        // A normalized contour never has an x coordinate above one. The
        // device can leave these sentinels untouched for a missing ordinal.
        paths.segments = vec![[2.; 4]; EDGES];
        Ok(paths)
    }
}

impl ImageContour {
    /// Device ABI. The last cell stores control codes as exactly representable floats.
    pub fn cells(self, dims: [u32; 2], transform: [f32; 6], base: u32) -> [[f32; 4]; 6] {
        let [a, b, c, d, e, f] = transform;
        let size = Vec2::from_array(dims.map(|v| v as f32));
        let center = Vec2::from_array(self.center);
        let radius = (center.max(Vec2::ONE - center) * size).length();
        let scale = size / radius;
        let blur = (Vec2::splat(self.blur * GRID as f32) / size)
            .round()
            .min(Vec2::splat(GRID as f32));
        [
            [a, b, c, 0.],
            [d, e, f, 0.],
            [center.x, center.y, scale.x, scale.y],
            [
                self.luma[0],
                self.luma[1],
                self.luma[2],
                (self.threshold * 257.).round(),
            ],
            [blur.x, blur.y, self.tolerance, self.ordinal as f32],
            [
                self.channel as f32,
                f32::from(self.invert),
                base as f32,
                GRID as f32,
            ],
        ]
    }

    pub(super) fn trace<E: From<ParticleError>>(
        self,
        source: AuxiliaryFloatFrame<'_>,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Option<Vec<[f32; 4]>>, E> {
        let extent = source.frame.extent();
        let cells = self.cells([extent.width(), extent.height()], source.transform, 0);
        let mut raw = vec![0u32; AREA];
        let mut filtered = vec![0u32; AREA];
        for y in 0..GRID {
            checkpoint()?;
            for x in 0..GRID {
                let uv = (Vec2::new(x as f32, y as f32) + 0.5) / GRID as f32;
                let p = sample(source.frame, affine(source.transform, uv), true);
                let (low, high) = (p.truncate().min_element(), p.truncate().max_element());
                let value = match self.channel {
                    1 => p.x * self.luma[0] + p.y * self.luma[1] + p.z * self.luma[2],
                    2 => p.x,
                    3 => p.y,
                    4 => p.z,
                    5 => p.w,
                    6 => high,
                    7 => low,
                    8 => (p.x + p.y + p.z) / 3.,
                    9 => {
                        if high > 0. {
                            (high - low) / high
                        } else {
                            0.
                        }
                    }
                    _ => return Err(ParticleError::InvalidControl("wave channel").into()),
                };
                raw[y * GRID + x] = (value.clamp(0., 1.) * 65535. + 0.5) as u32;
            }
        }
        for (axis, &radius) in cells[4][..2].iter().enumerate() {
            let radius = radius as usize;
            for line in 0..GRID {
                checkpoint()?;
                let at = |i| {
                    if axis == 0 {
                        line * GRID + i
                    } else {
                        i * GRID + line
                    }
                };
                let mut prefix = [0u32; GRID + 1];
                for i in 0..GRID {
                    prefix[i + 1] = prefix[i] + raw[at(i)];
                }
                for i in 0..GRID {
                    let a = i.saturating_sub(radius);
                    let b = (i + radius + 1).min(GRID);
                    filtered[at(i)] = (prefix[b] - prefix[a]) / (b - a) as u32;
                }
            }
            std::mem::swap(&mut raw, &mut filtered);
        }
        let active = |p: IVec2| {
            p.min_element() >= 0
                && p.max_element() < GRID as i32
                && ((raw[p.y as usize * GRID + p.x as usize] >= cells[3][3] as u32) != self.invert)
        };
        let mut visited = vec![false; AREA];
        let mut path = Vec::new();
        let mut ordinal = 0;
        let mut remaining = 4 * AREA;
        for seed in 0..AREA {
            if seed.is_multiple_of(GRID) {
                checkpoint()?;
            }
            let origin = IVec2::new((seed % GRID) as i32, (seed / GRID) as i32);
            if visited[seed] || !active(origin) || active(origin - IVec2::Y) {
                continue;
            }
            ordinal += 1;
            if ordinal == self.ordinal {
                path.try_reserve_exact(4 * AREA).map_err(|_| ParticleError::Allocation)?;
            }
            let mut p = origin;
            let mut dir = IVec2::X;
            loop {
                remaining = remaining.checked_sub(1).ok_or(ParticleError::WaveBudget)?;
                if dir == IVec2::X {
                    visited[p.y as usize * GRID + p.x as usize] = true;
                }
                if ordinal == self.ordinal {
                    path.push(p.as_vec2());
                }
                p += dir;
                let right = IVec2::new(-dir.y, dir.x);
                let cell = |offset: IVec2| p + (dir + offset - IVec2::ONE) / 2;
                if !active(cell(right)) {
                    dir = right;
                } else if active(cell(-right)) {
                    dir = -right;
                }
                if p == origin && dir == IVec2::X {
                    break;
                }
            }
            if ordinal == self.ordinal {
                let n = path.len();
                let [cx, cy, sx, sy] = cells[2];
                let k = self.tolerance.floor() as usize;
                let weight = self.tolerance.fract();
                let point = |i: usize| {
                    let a = (i * n) / EDGES;
                    let smooth = |offset: usize| {
                        (path[(a + offset) % n] + path[(a + n - (offset % n)) % n]) * 0.5
                    };
                    let p = smooth(k).lerp(smooth(k + 1), weight);
                    (p / GRID as f32 - Vec2::new(cx, cy)) * Vec2::new(sx, sy)
                };
                return Ok(Some(
                    (0..EDGES)
                        .map(|i| {
                            let a = point(i);
                            let b = point(i + 1);
                            [a.x, a.y, b.x, b.y]
                        })
                        .collect(),
                ));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AuxiliaryPolicy, AuxiliaryResolution, EffectColorDomain, EffectFloatFrameView,
        EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
    };
    use mondrian_core::{ColorFrameAlpha, ImageSampling};

    #[test]
    fn radio_waves_traces_distinct_islands_in_scan_order_after_the_source_transform() {
        let mut pixels = vec![[12., 0., 0., 0.]; AREA];
        for y in 13..44 {
            for x in 9..31 {
                pixels[y * GRID + x] = [0., 1., 0., 1.];
            }
        }
        for y in 20..70 {
            for x in 62..83 {
                pixels[y * GRID + x] = [1., 0., 0., 1.];
            }
        }
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let mut source = AuxiliaryFloatFrame::new(
            EffectFloatFrameView::new(
                EffectFrameExtent::new(GRID as u32, GRID as u32),
                format,
                ImageSampling::UNIT_SQUARE,
                &pixels,
            ),
            AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
        );
        let trace = |settings: ImageContour, raster| {
            settings.trace(raster, &mut || Ok::<_, ParticleError>(())).unwrap()
        };
        let settings = ImageContour {
            channel: 5,
            center: [0.5; 2],
            threshold: 127.,
            blur: 0.,
            tolerance: 0.,
            invert: false,
            ordinal: 1,
            luma: [0.2126, 0.7152, 0.0722],
        };
        let first = trace(settings, source).unwrap();
        assert!(first.iter().all(|p| p[0] < 0.));
        assert_eq!(first[0][..2], first[EDGES - 1][2..]);
        let second = trace(ImageContour { ordinal: 2, ..settings }, source).unwrap();
        assert!(second.iter().all(|p| p[0] > 0.));
        assert_eq!(trace(ImageContour { ordinal: 3, ..settings }, source), None);
        assert_eq!(
            trace(ImageContour { channel: 2, ..settings }, source).unwrap(),
            second
        );
        assert_eq!(
            trace(ImageContour { channel: 1, ..settings }, source).unwrap(),
            first
        );
        assert_ne!(
            trace(ImageContour { blur: 3., ..settings }, source).unwrap(),
            first
        );
        assert_ne!(
            trace(ImageContour { tolerance: 0.5, ..settings }, source).unwrap(),
            first
        );
        assert!(trace(ImageContour { invert: true, ..settings }, source)
            .unwrap()
            .iter()
            .any(|p| p[0] > 0.));
        source.transform = [-1., 0., 1., 0., 1., 0.];
        assert!(trace(settings, source).unwrap().iter().all(|p| p[0] > 0.));
    }
}
