//! Compact oriented scan conversion shared by the spatial and temporal paths.
//! Only the edge geometry is uploaded. No pixel or per-pixel weight is staged.
use super::{SimpleWireRemovalGrade, SimpleWireRemovalStyle, SLOPE_EPSILON};

#[derive(Clone, Copy)]
pub(super) struct Scan {
    grade: SimpleWireRemovalGrade,
    normal: [f64; 2],
    axis: usize,
    pub(super) lines: usize,
    cross: usize,
}

impl Scan {
    pub(super) fn new(grade: SimpleWireRemovalGrade, width: usize, height: usize) -> Option<Self> {
        let (_, normal) = grade.unit_frame()?;
        if grade.thickness <= 0. {
            return None;
        }
        // Traverse along the steeper component of the distance function, so
        // even nearly horizontal wires never need a frame-wide work strip.
        let axis = usize::from(normal[1].abs() > normal[0].abs());
        Some(Self {
            grade,
            normal,
            axis,
            lines: [height, width][axis],
            cross: [width, height][axis],
        })
    }

    pub(super) fn xy(self, line: usize, x: usize) -> [usize; 2] {
        if self.axis == 0 {
            [x, line]
        } else {
            [line, x]
        }
    }

    pub(super) fn displacement(self) -> [f64; 2] {
        let distance = f64::from(self.grade.thickness) + 1.;
        if self.grade.style == SimpleWireRemovalStyle::DisplaceHorizontal {
            [distance, 0.]
        } else {
            self.normal.map(|n| n * distance)
        }
    }

    pub(super) fn stride(self) -> usize {
        // Include both closed boundaries and one guard sample per side.
        ((f64::from(self.grade.thickness) / self.normal[self.axis].abs()).ceil() as usize + 3)
            .min(self.cross)
    }

    fn centre(self, line: usize) -> f64 {
        let i = self.axis;
        f64::from(self.grade.point_a[i])
            - (line as f64 - f64::from(self.grade.point_a[1 - i])) * self.normal[1 - i]
                / self.normal[i]
    }

    pub(super) fn range(self, line: usize) -> std::ops::Range<usize> {
        let half = f64::from(self.grade.thickness) * 0.5 / self.normal[self.axis].abs();
        let centre = self.centre(line);
        let start = ((centre - half).floor() as usize).min(self.cross);
        let end = (((centre + half).ceil() + 1.) as usize).min(self.cross);
        start..end
    }

    pub(super) fn weight(self, line: usize, x: usize) -> Option<(f64, f32)> {
        let [column, row] = self.xy(line, x);
        self.grade.band_geometry(column, row, self.normal).filter(|(_, w)| *w > 0.)
    }

    /// Find the sign change using the same f64 dot product as CPU. The
    /// algebraic root alone loses the exact sign of a tie at large origins.
    fn split(self, line: usize) -> usize {
        let mut x = (self.centre(line).ceil() as usize).min(self.cross);
        let right = |x| {
            let [column, row] = self.xy(line, x);
            let s = self.grade.signed_distance(column, row, self.normal);
            (s >= 0.) == (self.normal[self.axis] > 0.)
        };
        while x > 0 && right(x - 1) {
            x -= 1;
        }
        while x < self.cross && !right(x) {
            x += 1;
        }
        x
    }

    /// One clipped, monotonically increasing half-profile. The nearest
    /// samples to both ramp ends use exact CPU weights. Only interior samples
    /// use a relative distance, bounded by the maximum wire width.
    fn edge(self, line: usize, mut range: std::ops::Range<usize>, reverse: bool) -> [u32; 5] {
        let value = |x| self.weight(line, x).map_or(0., |(_, w)| w);
        while !range.is_empty() && value(range.start) == 0. {
            range.start += 1;
        }
        while !range.is_empty() && value(range.end - 1) == 0. {
            range.end -= 1;
        }
        if range.is_empty() {
            return [0; 5];
        }
        let x = |i| {
            if reverse {
                range.end - 1 - i
            } else {
                range.start + i
            }
        };
        let mut lo = 0;
        let mut hi = range.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            if value(x(mid)) < 1. {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        [
            range.start as u32,
            range.end as u32,
            lo as u32,
            value(x(0)).to_bits(),
            value(x(lo.saturating_sub(1))).to_bits(),
        ]
    }
}

const HEADER: usize = 16;
const LINE: usize = 10;

impl SimpleWireRemovalGrade {
    pub(crate) fn axis_halo(self) -> [u32; 2] {
        if !self.style.uses_mirror_blend() {
            return [0; 2];
        }
        Scan::new(self, 1, 1).map_or([0; 2], |scan| {
            scan.displacement().map(|v| v.abs().ceil() as u32)
        })
    }
    /// Size of the device header and oriented line profiles. No frame-sized map.
    pub fn gpu_upload_bytes(self, width: u32, height: u32) -> u64 {
        let lines = Scan::new(self, width as usize, height as usize).map_or(0, |s| s.lines as u64);
        (HEADER as u64 + lines * LINE as u64) * 4
    }

    /// Build two constant displacement footprints and a pair of ramp records
    /// per scanline. Frames, including the stage input at the sampled time,
    /// stay on the device.
    pub fn gpu_words(self, width: u32, height: u32) -> Vec<u32> {
        let mut words = Vec::with_capacity((self.gpu_upload_bytes(width, height) / 4) as usize);
        let Some(scan) = Scan::new(self, width as usize, height as usize) else {
            return vec![0; HEADER];
        };
        let increment = (scan.normal[scan.axis].abs() * 2.
            / f64::from(self.thickness)
            / f64::from(self.slope).max(SLOPE_EPSILON))
        .min(1.) as f32;
        words.extend([
            1,
            self.style.as_u32(),
            scan.axis as u32,
            u32::from(scan.normal[scan.axis] > 0.),
            increment.to_bits(),
            self.mirror_blend.to_bits(),
            0,
            0,
        ]);
        for sign in [1., -1.] {
            let offset = scan.displacement().map(|v| v * sign);
            words.extend(offset.map(|v| v.floor() as i32 as u32));
            words.extend(offset.map(|v| ((v - v.floor()) as f32).to_bits()));
        }
        for line in 0..scan.lines {
            let range = scan.range(line);
            let split = scan.split(line).clamp(range.start, range.end);
            words.extend(scan.edge(line, range.start..split, false));
            words.extend(scan.edge(line, split..range.end, true));
        }
        words
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_scan_reproduces_boundaries_ties_and_fractional_softness() {
        for (a, b) in [
            ([0., 0.], [0., 52.]),
            ([20., 32.], [0., 32.]),
            ([-999_999., -999_998.], [999_998., 999_999.]),
            ([999_998., 999_999.], [-999_999., -999_998.]),
            ([14.25, 9.625], [0.125, 3.75]),
            ([0., 0.], [1e-7, 0.001]),
        ] {
            for (thickness, slope) in [
                (2., 0.),
                (100., 1.),
                (0.125, 0.2),
                (22.125, 0.999),
                (45., 0.000001),
            ] {
                let g = SimpleWireRemovalGrade::new(
                    a,
                    b,
                    SimpleWireRemovalStyle::Displace,
                    thickness,
                    slope,
                    1.,
                    0,
                )
                .unwrap();
                let data = g.gpu_words(81, 67);
                let scan = Scan::new(g, 81, 67).unwrap();
                assert_eq!(data.len() as u64 * 4, g.gpu_upload_bytes(81, 67));
                assert!(scan.stride() * scan.lines <= 81 * 67);
                for line in 0..scan.lines {
                    assert!(scan.range(line).len() <= scan.stride());
                    let start = HEADER + line * LINE;
                    for x in 0..scan.cross {
                        let [column, row] = scan.xy(line, x);
                        let expected = g.band_weight(column, row).unwrap_or(0.);
                        let right = x >= data[start + 1] as usize;
                        let offset = start + if right { 5 } else { 0 };
                        let [begin, end, count, first, last]: [u32; 5] =
                            data[offset..offset + 5].try_into().unwrap();
                        if !(begin as usize..end as usize).contains(&x) {
                            assert_eq!(expected, 0.);
                            continue;
                        }
                        let s = g.signed_distance(column, row, scan.normal);
                        assert_eq!(s >= 0., right == (data[3] != 0));
                        let i = if right {
                            end - 1 - x as u32
                        } else {
                            x as u32 - begin
                        };
                        let actual = if i >= count {
                            1.
                        } else if i + 1 == count {
                            f32::from_bits(last)
                        } else {
                            f32::from_bits(first) + i as f32 * f32::from_bits(data[4])
                        };
                        assert!((expected - actual).abs() <= 1.2e-7);
                    }
                }
            }
        }
    }

    #[test]
    fn wire_scan_storage_is_linear_in_the_major_dimension() {
        let g = SimpleWireRemovalGrade::new(
            [0., 0.],
            [8192., 8192.],
            SimpleWireRemovalStyle::Displace,
            100.,
            0.5,
            0.25,
            5,
        )
        .unwrap();
        let scan = Scan::new(g, 8192, 8192).unwrap();
        assert_eq!(scan.stride(), 145);
        assert_eq!(g.gpu_upload_bytes(8192, 8192), 327_744);
        assert_eq!(g.gpu_words(8192, 8192).len() * 4, 327_744);
    }
}
