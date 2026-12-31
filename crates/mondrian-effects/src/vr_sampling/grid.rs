//! Integer, half-open eye and face rectangles. The last segment receives
//! any fractional remainder. Never clamp taps against the combined frame.
use super::{SphereLayout, Vector, VrFrameLayout};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rect {
    pub origin: [u32; 2],
    pub size: [u32; 2],
}

impl Rect {
    pub fn eyes(size: [u32; 2], layout: VrFrameLayout) -> [Self; 2] {
        let all = Self { origin: [0, 0], size };
        match layout {
            VrFrameLayout::Monoscopic => [all; 2],
            VrFrameLayout::OverUnder => [0, 1].map(|i| all.cell([0, i], [1, 2])),
            VrFrameLayout::SideBySide => [0, 1].map(|i| all.cell([i, 0], [2, 1])),
        }
    }

    fn cell(self, index: [u32; 2], divisions: [u32; 2]) -> Self {
        let edge = |i: usize, k: u32| self.size[i] * k / divisions[i];
        Self {
            origin: [0, 1].map(|i| self.origin[i] + edge(i, index[i])),
            size: [0, 1].map(|i| edge(i, index[i] + 1) - edge(i, index[i])),
        }
    }

    pub fn face(self, face: u32) -> Self {
        self.cell([face % 3, face / 3], [3, 2])
    }

    pub fn contains(self, at: [i32; 2]) -> bool {
        (0..2).all(|i| ((at[i] - self.origin[i] as i32) as u32) < self.size[i])
    }

    pub fn valid(self, projection: SphereLayout) -> bool {
        let [w, h] = self.size;
        match projection {
            SphereLayout::VerticalCross => w >= 3 && h >= 4,
            SphereLayout::Cube => w >= 3 && h >= 2,
            SphereLayout::Equirectangular | SphereLayout::Fisheye => w != 0 && h != 0,
        }
    }

    /// Unit plane coordinate in [-1,1], extended for adjacent-face taps.
    pub fn plane(self, at: [i32; 2]) -> [f32; 2] {
        [0, 1].map(|i| {
            let d = 2 * (at[i] - self.origin[i] as i32) + 1 - self.size[i] as i32;
            d as f32 / self.size[i] as f32
        })
    }

    /// Continuous pixel-index coordinates relative to this rectangle.
    pub fn texel(self, plane: [f32; 2]) -> [f32; 2] {
        [0, 1].map(|i| plane[i] * (0.5 * self.size[i] as f32) + 0.5 * (self.size[i] - 1) as f32)
    }

    pub fn cube_ray(self, at: [i32; 2]) -> Vector {
        let x = at[0] as u32 - self.origin[0];
        let y = at[1] as u32 - self.origin[1];
        let face = u32::from(x >= self.size[0] / 3)
            + u32::from(x >= self.size[0] * 2 / 3)
            + 3 * u32::from(y >= self.size[1] / 2);
        face_ray(face, self.face(face).plane(at))
    }

    fn source_face(self, face: u32, cross: bool) -> Self {
        if cross {
            self.cell(
                [[2, 1], [0, 1], [1, 0], [1, 2], [1, 1], [1, 3]][face as usize],
                [3, 4],
            )
        } else {
            self.face(face)
        }
    }

    pub(super) fn oriented(self, face: u32, uv: [f32; 2], cross: bool) -> (Self, [f32; 2]) {
        let p = if cross && face == 5 {
            uv.map(|v| -v)
        } else {
            uv
        };
        (self.source_face(face, cross), p)
    }

    pub fn cube_tap(self, face: u32, tile: Self, at: [i32; 2], cross: bool) -> [i32; 2] {
        if tile.contains(at) {
            return at;
        }
        let mut p = tile.plane(at);
        if cross && face == 5 {
            p = p.map(|v| -v);
        }
        let (neighbor, st) = face_plane(face_ray(face, p));
        let (next, st) = self.oriented(neighbor, st, cross);
        let texel = next.texel(st);
        [0, 1].map(|i| {
            next.origin[i] as i32
                + ((texel[i] + 0.5).floor() as i32).clamp(0, next.size[i] as i32 - 1)
        })
    }
}

fn face_ray(face: u32, [u, v]: [f32; 2]) -> Vector {
    match face {
        0 => [1., -v, -u],
        1 => [-1., -v, u],
        2 => [u, 1., v],
        3 => [u, -1., -v],
        4 => [u, -v, 1.],
        _ => [-u, -v, -1.],
    }
}

pub(crate) fn face_plane([x, y, z]: Vector) -> (u32, [f32; 2]) {
    let [a, b, c] = [x.abs(), y.abs(), z.abs()];
    if a >= b && a >= c {
        if x > 0. {
            (0, [-z / a, -y / a])
        } else {
            (1, [z / a, -y / a])
        }
    } else if b >= c {
        if y > 0. {
            (2, [x / b, z / b])
        } else {
            (3, [x / b, -z / b])
        }
    } else if z > 0. {
        (4, [x / c, -y / c])
    } else {
        (5, [-x / c, -y / c])
    }
}
