//! Compact oriented scan conversion shared by the spatial and temporal paths.
//! Only the edge geometry is uploaded. No pixel or per-pixel weight is staged.
use super::{SimpleWireRemovalGrade, SimpleWireRemovalStyle, SLOPE_EPSILON};

#[derive(Clone, Copy)]
pub(super) struct Scan {
    grade: SimpleWireRemovalGrade,
    normal: [f64; 2],
    // The signed-distance gradient and tap displacement scale in opposite ways.
    gradient: [f64; 2],
    axis: usize,
    pub(super) lines: usize,
    cross: usize,
}

impl Scan {
    pub(super) fn new(grade: SimpleWireRemovalGrade, width: usize, height: usize) -> Option<Self> {
        let (_, normal) = grade.unit_frame()?;
        if grade.thickness <= 0. || width == 0 || height == 0 {
            return None;
        }
        let step = grade.reference_grid.map_or([1.; 2], |[w, h]| {
            [f64::from(w) / width as f64, f64::from(h) / height as f64]
        });
        let gradient = [normal[0] * step[0], normal[1] * step[1]];
        // Traverse along the steeper component of the distance function, so
        // even nearly horizontal wires never need a frame-wide work strip.
        let axis = usize::from(gradient[1].abs() > gradient[0].abs());
        Some(Self {
            grade,
            normal,
            gradient,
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
        let direction = if self.grade.style == SimpleWireRemovalStyle::DisplaceHorizontal {
            [1., 0.]
        } else {
            self.normal
        };
        let taps = direction.map(|n| n * distance);
        let Some(grid) = self.grade.reference_grid else {
            return taps;
        };
        let actual = self.xy(self.lines, self.cross);
        std::array::from_fn(|i| taps[i] * actual[i] as f64 / f64::from(grid[i]))
    }

    pub(super) fn stride(self) -> usize {
        // Include both closed boundaries and one guard sample per side.
        ((f64::from(self.grade.thickness) / self.gradient[self.axis].abs()).ceil() as usize)
            .saturating_add(3)
            .min(self.cross)
    }

    fn reference_point(self, line: usize, x: usize) -> [f64; 2] {
        let p = self.xy(line, x).map(|v| v as f64);
        let Some(grid) = self.grade.reference_grid else {
            return p;
        };
        // Divide last: multiplying by a pre-rounded ratio can move a pixel
        // lying exactly on the wire to the other side of the mirror tie.
        let actual = self.xy(self.lines, self.cross);
        std::array::from_fn(|i| (p[i] + 0.5) * f64::from(grid[i]) / actual[i] as f64 - 0.5)
    }

    fn centre(self, line: usize) -> f64 {
        let s0 = self.grade.signed_distance(self.reference_point(line, 0), self.normal);
        -s0 / self.gradient[self.axis]
    }

    pub(super) fn range(self, line: usize) -> std::ops::Range<usize> {
        let half = f64::from(self.grade.thickness) * 0.5 / self.gradient[self.axis].abs();
        let centre = self.centre(line);
        let start = ((centre - half).floor() as usize).min(self.cross);
        let end = (((centre + half).ceil() + 1.) as usize).min(self.cross);
        start..end
    }

    pub(super) fn weight(self, line: usize, x: usize) -> Option<(f64, f32)> {
        self.grade
            .band_geometry(self.reference_point(line, x), self.normal)
            .filter(|(_, w)| *w > 0.)
    }

    /// Find the sign change using the same f64 dot product as CPU. The
    /// algebraic root alone loses the exact sign of a tie at large origins.
    fn split(self, line: usize) -> usize {
        let mut x = (self.centre(line).ceil() as usize).min(self.cross);
        let right = |x| {
            let s = self.grade.signed_distance(self.reference_point(line, x), self.normal);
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
    /// use a relative distance, bounded by the projected wire width.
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
            scan.displacement().map(|v| {
                if self.reference_grid.is_some() && v != 0. {
                    // The graph does not yet have the actual raster scale.
                    u32::MAX
                } else {
                    v.abs().ceil() as u32
                }
            })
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
        let increment = (scan.gradient[scan.axis].abs() * 2.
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
    use super::super::{simple_wire_removal_frame_f32, simple_wire_removal_frame_offset_f32};
    use super::*;

    fn diagonal(style: SimpleWireRemovalStyle) -> SimpleWireRemovalGrade {
        SimpleWireRemovalGrade::new([960.5, 541.5], [957.5, 537.5], style, 9., 0.5, 1., -1)
            .unwrap()
            .with_reference_grid([1920, 1080])
            .unwrap()
    }

    #[test]
    fn wire_grid_projects_the_authored_normal_independently_of_the_distance_gradient() {
        // At (480,135), the project coordinate is exactly point A. The
        // normal is (0.8,-0.6), the projected sampling vector (4,-1.5)
        // but the gradient is (1.6,-2.4). The mirror tie takes the minus tap.
        let (width, height) = (960, 270);
        let centre = 135 * width + 480;
        let input: Vec<_> = (0..width * height)
            .map(|i| [(i % width) as f32, (i / width) as f32, -1., 1.])
            .collect();
        for (style, expected, halo) in [
            (
                SimpleWireRemovalStyle::Displace,
                [476., 136.5, -1., 1.],
                [u32::MAX; 2],
            ),
            (
                SimpleWireRemovalStyle::DisplaceHorizontal,
                [475., 135., -1., 1.],
                [u32::MAX, 0],
            ),
        ] {
            let grade = diagonal(style);
            let mut pixels = input.clone();
            assert!(simple_wire_removal_frame_f32(
                &mut pixels,
                width,
                height,
                grade
            ));
            assert_eq!(pixels[centre], expected);
            assert_eq!(pixels[centre + 2 * width], input[centre + 2 * width]);
            assert_eq!(grade.axis_halo(), halo);
            assert_eq!(grade.gpu_upload_bytes(960, 540), 64 + 540 * 40);
            assert_eq!(grade.gpu_upload_bytes(960, 270), 64 + 960 * 40);
            assert_eq!(grade.gpu_words(960, 270).len() * 4, 64 + 960 * 40);
        }
    }

    #[test]
    fn wire_grid_fade_and_frame_offset_share_bounds_and_keep_the_neighbour_at_the_same_texel() {
        let (width, height) = (960, 270);
        let centre = 135 * width + 480;
        let input = [2., -1., 4., 1.];
        let mut faded = vec![input; width * height];
        let mut repaired = faded.clone();
        let mut neighbor = vec![[0., 2., 0., 1.]; width * height];
        neighbor[centre] = [3., -2., 1., 0.];
        let fade = diagonal(SimpleWireRemovalStyle::Fade);
        let offset = diagonal(SimpleWireRemovalStyle::FrameOffset);
        assert!(simple_wire_removal_frame_f32(
            &mut faded, width, height, fade
        ));
        assert!(simple_wire_removal_frame_offset_f32(
            &mut repaired,
            &neighbor,
            width,
            height,
            &offset
        ));
        assert_eq!(faded[centre], [0.; 4]);
        assert_eq!(repaired[centre], neighbor[centre]);
        for i in [centre - width, centre + width] {
            let weight = 14. / 15.;
            assert!((faded[i][3] - (1. - weight)).abs() < 1e-6);
            assert!((repaired[i][0] - 2. * (1. - weight)).abs() < 1e-6);
        }
        for i in [centre - 2 * width, centre + 2 * width] {
            assert_eq!(faded[i], input);
            assert_eq!(repaired[i], input);
        }
        assert_eq!(offset.axis_halo(), [0, 0]);
    }

    #[test]
    fn wire_grid_keeps_a_vertical_strip_at_half_resolution_and_caps_zoomed_storage() {
        let grade = SimpleWireRemovalGrade::new(
            [960., 810.],
            [960., 270.],
            SimpleWireRemovalStyle::Displace,
            2.,
            0.5,
            0.25,
            0,
        )
        .unwrap();
        assert!(grade.with_reference_grid([0, 1080]).is_none());
        let bound = grade.with_reference_grid([1920, 1080]).unwrap();
        let scan = Scan::new(bound, 960, 540).unwrap();
        assert_eq!(scan.weight(539, 480), Some((0.5, 1.)));
        assert_eq!(scan.weight(539, 479), None);
        assert_eq!(scan.displacement(), [1.5, 0.]);
        assert_eq!(Scan::new(grade, 960, 540).unwrap().weight(539, 480), None);
        let zoom = grade.with_reference_grid([1, 1]).unwrap();
        for (w, h) in [(1, 8192), (8192, 1), (8192, 8192)] {
            let scan = Scan::new(zoom, w, h).unwrap();
            assert!(scan.stride() * scan.lines <= w * h);
            assert_eq!(scan.stride(), w);
        }
    }

    #[test]
    fn wire_grid_preserves_exact_ties_at_non_integer_ratios() {
        let grade = SimpleWireRemovalGrade::new(
            [29.5, 6.],
            [29.5, 0.],
            SimpleWireRemovalStyle::Displace,
            3.,
            0.,
            1.,
            0,
        )
        .unwrap()
        .with_reference_grid([640, 7])
        .unwrap();
        let scan = Scan::new(grade, 1248, 7).unwrap();
        assert_eq!(scan.weight(5, 58), Some((0., 1.)));
        assert_eq!(scan.split(5), 58);
        let words = grade.gpu_words(1248, 7);
        assert_eq!(words[HEADER + 5 * LINE + 5], 58);
    }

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
                        let s = g.signed_distance([column as f64, row as f64], scan.normal);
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
