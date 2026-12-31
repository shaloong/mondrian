//! Spherical sampling in scene-linear RGB, right/up/forward coordinates.
//! Angles are half turns. A packed eye is an independent raster with a
//! separate seam, pole convention and set of cubemap neighbors.
use crate::vr_rotate_sphere::VrFrameLayout;
pub(crate) mod angles;
pub(crate) mod grid;
use grid::Rect;
type Vector = [f32; 3];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum SphereLayout {
    Equirectangular,
    Cube,
    Fisheye,
    VerticalCross,
}

impl SphereLayout {
    pub fn accepts(self, size: [u32; 2]) -> bool {
        size.iter().all(|&n| n <= 1 << 23) && (Rect { origin: [0; 2], size }).valid(self)
    }
}

pub struct SphereSampler<'a> {
    input: &'a [[f32; 4]],
    stride: usize,
    layout: SphereLayout,
    eye: Rect,
    lens: f32,
    premultiplied: bool,
}

impl<'a> SphereSampler<'a> {
    /// A complete straight-alpha environment. A fisheye probe spans 360°.
    pub fn new(pixels: &'a [[f32; 4]], size: [u32; 2], layout: SphereLayout) -> Option<Self> {
        if !layout.accepts(size)
            || (size[0] as usize).checked_mul(size[1] as usize)? != pixels.len()
        {
            return None;
        }
        Some(Self::for_eye(
            pixels,
            size[0],
            layout,
            Rect { origin: [0; 2], size },
            1.,
            false,
        ))
    }

    pub(crate) fn for_eye(
        input: &'a [[f32; 4]],
        width: u32,
        layout: SphereLayout,
        eye: Rect,
        lens: f32,
        premultiplied: bool,
    ) -> Self {
        Self {
            input,
            stride: width as usize,
            layout,
            eye,
            lens,
            premultiplied,
        }
    }

    /// Supply a nonzero finite direction; normalization is unnecessary.
    pub fn sample(&self, ray: Vector, filtered: bool) -> [f32; 4] {
        if !ray.iter().all(|v| v.is_finite()) || ray == [0.; 3] {
            return [0.; 4];
        }
        let Some((face, uv)) = project(self.layout, self.lens, ray) else {
            return [0.; 4];
        };
        let eye = self.eye;
        let (tile, uv) = match self.layout {
            SphereLayout::Cube | SphereLayout::VerticalCross => {
                eye.oriented(face, uv, self.layout == SphereLayout::VerticalCross)
            }
            _ => (eye, uv),
        };
        let p = tile.texel(uv);
        if !filtered {
            return self.tap(eye, face, tile, p.map(|x| (x + 0.5).floor() as i32), false);
        }
        self.filtered(eye, face, tile, p)
    }
}

pub(crate) fn in_circle([u, v]: [f32; 2]) -> bool {
    u * u + v * v <= 1.
}

impl SphereSampler<'_> {
    fn read(&self, [x, y]: [i32; 2]) -> [f32; 4] {
        self.input[y as usize * self.stride + x as usize]
    }

    fn tap(&self, eye: Rect, face: u32, tile: Rect, offset: [i32; 2], associate: bool) -> [f32; 4] {
        let at = [0, 1].map(|i| tile.origin[i] as i32 + offset[i]);
        let [w, h] = tile.size.map(|n| n as i32);
        let point = match self.layout {
            SphereLayout::Equirectangular => [
                tile.origin[0] as i32 + offset[0].rem_euclid(w),
                tile.origin[1] as i32 + offset[1].clamp(0, h - 1),
            ],
            SphereLayout::Cube | SphereLayout::VerticalCross => {
                eye.cube_tap(face, tile, at, self.layout == SphereLayout::VerticalCross)
            }
            SphereLayout::Fisheye => {
                if !tile.contains(at) || !in_circle(tile.plane(at)) {
                    return [0.; 4];
                }
                at
            }
        };
        let p = self.read(point);
        if !associate || self.premultiplied {
            p
        } else {
            [p[0] * p[3], p[1] * p[3], p[2] * p[3], p[3]]
        }
    }

    fn filtered(&self, eye: Rect, face: u32, tile: Rect, [x, y]: [f32; 2]) -> [f32; 4] {
        let [ix, iy] = [x.floor() as i32, y.floor() as i32];
        let tap = |dx, dy| self.tap(eye, face, tile, [ix + dx, iy + dy], true);
        let fx = x - ix as f32;
        let top = lerp(tap(0, 0), tap(1, 0), fx);
        let bottom = lerp(tap(0, 1), tap(1, 1), fx);
        let [r, g, b, a] = lerp(top, bottom, y - iy as f32);
        if self.premultiplied {
            [r, g, b, a]
        } else if a == 0. {
            [0.; 4]
        } else {
            [r / a, g / a, b / a, a]
        }
    }
}

fn lerp(a: [f32; 4], b: [f32; 4], f: f32) -> [f32; 4] {
    [0, 1, 2, 3].map(|i| a[i] * (1. - f) + b[i] * f)
}

fn project(layout: SphereLayout, lens: f32, [x, y, z]: Vector) -> Option<(u32, [f32; 2])> {
    match layout {
        SphereLayout::Cube | SphereLayout::VerticalCross => Some(grid::face_plane([x, y, z])),
        SphereLayout::Equirectangular => Some((
            0,
            [
                angles::angle(x, z),
                -2. * angles::angle(y, (x * x + z * z).sqrt()),
            ],
        )),
        SphereLayout::Fisheye => {
            let r = (x * x + y * y).sqrt();
            let theta = angles::angle(r, z);
            if theta > lens {
                return None;
            }
            let radius = theta / lens;
            if r == 0. {
                Some((0, [radius, 0.]))
            } else {
                let gain = radius / r;
                Some((0, [x * gain, -y * gain]))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_cross_rotates_the_rear_tile_and_excludes_unused_cells() {
        let colors = (0..108)
            .map(|p| {
                let (x, y) = (p % 9, p / 9);
                if x / 3 == 1 || y / 3 == 1 {
                    [x as f32, y as f32, 1., 0.5]
                } else {
                    [0., 0., -1e4, 1.]
                }
            })
            .collect::<Vec<_>>();
        let sampler = SphereSampler::new(&colors, [9, 12], SphereLayout::VerticalCross).unwrap();
        for (ray, expected) in [
            ([0., 0., 1.], [4., 4.]),
            ([1., 0., 0.], [7., 4.]),
            ([-1., 0., 0.], [1., 4.]),
            ([0., 1., 0.], [4., 1.]),
            ([0., -1., 0.], [4., 7.]),
            ([0., 0., -1.], [4., 10.]),
            ([0.65, 0.65, -1.], [5., 11.]),
        ] {
            assert_eq!(
                sampler.sample(ray, false),
                [expected[0], expected[1], 1., 0.5]
            );
        }
        for x in [-1., 1.] {
            for y in [-1., 1.] {
                for z in [-1., 1.] {
                    let p = sampler.sample([x, y, z], true);
                    assert_eq!(p[2..], [1., 0.5]);
                }
            }
        }
        for ray in [[0.; 3], [f32::NAN, 1., 0.]] {
            assert_eq!(sampler.sample(ray, true), [0.; 4]);
        }
        assert!(SphereSampler::new(&colors, [6, 17], SphereLayout::VerticalCross).is_none());
    }
}
