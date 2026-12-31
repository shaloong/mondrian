//! Shared scalar camera, projection, surface filtering and tile bins.
//! Coordinates are normalized by physical picture height.
use crate::{EffectFloatFrameError, EffectFloatFrameView};
use glam::{DMat3, DVec2, DVec3, Vec2, Vec3, Vec4};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum CardProjection {
    Perspective,
    Orthographic,
    CornerPin,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum CardLight {
    Parallel,
    Point,
    Unlit,
}
/// Permutations over XYZ axes or the operations scale, rotate and translate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CardOrder {
    Abc,
    Acb,
    Bac,
    Bca,
    Cab,
    Cba,
}
impl CardOrder {
    fn indices(self) -> [u32; 3] {
        match self {
            Self::Abc => [0, 1, 2],
            Self::Acb => [0, 2, 1],
            Self::Bac => [1, 0, 2],
            Self::Bca => [1, 2, 0],
            Self::Cab => [2, 0, 1],
            Self::Cba => [2, 1, 0],
        }
    }
    pub(crate) fn code(self) -> u32 {
        let [a, b, c] = self.indices();
        a | (b << 2) | (c << 4)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CardCamera {
    pub projection: CardProjection,
    pub rotation: [f32; 3],
    pub position: [f32; 2],
    pub distance: f32,
    pub focal_length: f32,
    pub order: CardOrder,
    pub translate_first: bool,
    pub corners: [[f32; 2]; 4],
    pub auto_focal: bool,
    pub corner_focal: f32,
}
impl Default for CardCamera {
    fn default() -> Self {
        Self {
            projection: CardProjection::Perspective,
            rotation: [0.; 3],
            position: [128.; 2],
            distance: 2.,
            focal_length: 70.,
            order: CardOrder::Abc,
            translate_first: false,
            corners: [[0., 0.], [256., 0.], [0., 256.], [256., 256.]],
            auto_focal: false,
            corner_focal: 70.,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CardLighting {
    pub kind: CardLight,
    pub intensity: f32,
    pub color: [f32; 4],
    pub position: [f32; 2],
    pub depth: f32,
    pub ambient: f32,
    pub diffuse: f32,
    pub specular: f32,
    pub sharpness: f32,
}
impl Default for CardLighting {
    fn default() -> Self {
        Self {
            kind: CardLight::Parallel,
            intensity: 1.,
            color: [1.; 4],
            position: [128.; 2],
            depth: 1.,
            ambient: 0.25,
            diffuse: 0.75,
            specular: 0.,
            sharpness: 10.,
        }
    }
}

fn corner_pin(c: CardCamera, aspect: f64) -> Option<(DMat3, f64)> {
    let [a, b, d, e] = c.corners.map(|p| DVec2::from_array(p.map(f64::from)) / 256.);
    let edges = [b - a, e - b, d - e, a - d];
    let turns = std::array::from_fn::<_, 4, _>(|i| edges[i].perp_dot(edges[(i + 1) % 4]));
    if !turns.into_iter().all(|t| t > 1e-12) && !turns.into_iter().all(|t| t < -1e-12) {
        return None;
    }
    // Solve H*[u,v,1]. At the four corners the homogeneous denominators
    // are 1, 1+g, 1+h and 1+g+h. A convex pin has no interior pole.
    let residual = a - b - d + e;
    let determinant = (b - e).perp_dot(d - e);
    let g = residual.perp_dot(d - e) / determinant;
    let h = (b - e).perp_dot(residual) / determinant;
    let x = (b * (1. + g) - a).extend(g);
    let y = (d * (1. + h) - a).extend(h);
    let focal = if c.auto_focal {
        let physical = |v: DVec3| DVec2::new((v.x - 0.5 * v.z) * aspect, v.y - 0.5 * v.z);
        let square = -physical(x).dot(physical(y)) / (g * h);
        if square > 0. && square.is_finite() {
            square.sqrt().clamp(2. / 7., 200. / 7.)
        } else {
            2.
        }
    } else {
        f64::from(c.corner_focal) / 35.
    };
    Some((DMat3::from_cols(x, y, a.extend(1.)), focal))
}

/// Rows 0..3 produce homogeneous raster coordinates. Row 3 gives the
/// independent camera distance, including under orthographic projection.
pub(crate) fn matrix(c: CardCamera, aspect: f32) -> [[f32; 4]; 4] {
    let aspect = f64::from(aspect);
    let [x, y, z] = c.rotation.map(|angle| f64::from(angle).rem_euclid(360.).to_radians());
    let rotations = [
        DMat3::from_rotation_x(-x),
        DMat3::from_rotation_y(-y),
        DMat3::from_rotation_z(-z),
    ];
    let rotation = c
        .order
        .indices()
        .into_iter()
        .fold(DMat3::IDENTITY, |r, i| rotations[i as usize] * r);
    let offset = DVec3::new(
        (0.5 - f64::from(c.position[0]) / 256.) * aspect,
        0.5 - f64::from(c.position[1]) / 256.,
        f64::from(c.distance),
    );
    let origin = if c.translate_first {
        rotation * offset
    } else {
        offset
    };
    let (warp, focal) = if c.projection == CardProjection::CornerPin {
        let Some(result) = corner_pin(c, aspect) else {
            return [[0.; 4]; 4];
        };
        result
    } else {
        (DMat3::IDENTITY, f64::from(c.focal_length) / 35.)
    };
    let orthographic = c.projection == CardProjection::Orthographic;
    let columns = [rotation.x_axis, rotation.y_axis, rotation.z_axis, origin];
    let projected = std::array::from_fn::<_, 4, _>(|i| {
        let p = columns[i];
        let w = if orthographic {
            if i == 3 {
                2.
            } else {
                0.
            }
        } else {
            p.z
        };
        let q = warp * DVec3::new(p.x * focal / aspect + 0.5 * w, p.y * focal + 0.5 * w, w);
        [q.x, q.y, q.z, p.z]
    });
    std::array::from_fn(|r| std::array::from_fn(|i| projected[i][r] as f32))
}
pub(crate) const BASE_SHIFT: u32 = 3;
pub(crate) fn head_count(mut size: [u32; 2]) -> Option<u32> {
    let mut total = 0u32;
    size = size.map(|n| n.div_ceil(1 << BASE_SHIFT));
    while !size.contains(&0) {
        total = total.checked_add(size[0].checked_mul(size[1])?)?;
        if size == [1, 1] {
            break;
        }
        size = size.map(|n| n.div_ceil(2));
    }
    Some(total)
}

pub(crate) fn sample(frame: EffectFloatFrameView<'_>, uv: Vec2, associated: bool) -> Vec4 {
    let width = frame.extent().width();
    let height = frame.extent().height();
    if width == 0 || height == 0 {
        return Vec4::ZERO;
    }
    let size = Vec2::new(width as f32, height as f32);
    let p = (uv * size - Vec2::splat(0.5)).clamp(Vec2::ZERO, size - Vec2::ONE);
    let f = p - p.floor();
    let tap = |x: u32, y: u32| {
        let px = Vec4::from_array(frame.pixels()[(y * width + x) as usize]);
        if !px.is_finite() {
            return Vec4::ZERO;
        }
        if !associated {
            return px;
        }
        let a = px.w.clamp(0., 1.);
        (px.truncate() * a).extend(a)
    };
    let x = p.x as u32;
    let y = p.y as u32;
    let line = |j| tap(x, j) * (1. - f.x) + tap((x + 1).min(width - 1), j) * f.x;
    line(y) * (1. - f.y) + line((y + 1).min(height - 1)) * f.y
}

pub(crate) fn affine(t: [f32; 6], p: Vec2) -> Vec2 {
    let [a, b, c, d, e, f] = t;
    Vec2::new((a * p.x + b * p.y) + c, (d * p.x + e * p.y) + f)
}

pub(crate) fn reserve<T>(n: usize) -> Result<Vec<T>, EffectFloatFrameError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(n)
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable {
            required_bytes: n.saturating_mul(size_of::<T>()),
        })?;
    Ok(values)
}

/// Fixed evaluation avoids backend-dependent reciprocal rounding at shared edges.
pub(crate) fn reciprocal(v: f32) -> f32 {
    let x = v.abs();
    let mut r = f32::from_bits(0x7ef3_11c3u32.wrapping_sub(x.to_bits()));
    for _ in 0..4 {
        r *= 2. - x * r
    }
    r.copysign(v)
}
pub(crate) fn unit(v: Vec3) -> Vec3 {
    let square = v.dot(v);
    if square < 1e-30 {
        return Vec3::ZERO;
    }
    let mut r = f32::from_bits(0x5f37_59df - (square.to_bits() >> 1));
    for _ in 0..4 {
        r *= 1.5 - ((0.5 * square) * r) * r
    }
    v * r
}

pub(crate) fn rotation(degrees: f32) -> Vec2 {
    let q = (degrees * (1. / 90.) + 0.5).floor();
    let x = (degrees - q * 90.) * (std::f32::consts::PI / 180.);
    let x2 = x * x;
    let c = 1.
        + x2 * (-0.5
            + x2 * (0.04166664 + x2 * (-0.00138884 + x2 * (0.00002476 - x2 * 0.00000026))));
    let s = x
        * (1. + x2 * (-0.16666667 + x2 * (0.008333333 + x2 * (-0.000198408 + x2 * 0.0000027526))));
    match q as i32 & 3 {
        0 => Vec2::new(c, s),
        1 => Vec2::new(-s, c),
        2 => Vec2::new(-c, -s),
        _ => Vec2::new(s, -c),
    }
}
pub(crate) fn rotate(mut v: Vec3, axis: usize, r: Vec2) -> Vec3 {
    let i = (axis + 1) % 3;
    let j = (axis + 2) % 3;
    let a = v[i] * r.x - v[j] * r.y;
    let b = v[j] * r.x + v[i] * r.y;
    v[i] = a;
    v[j] = b;
    v
}

fn pow_highlight(mut base: f32, p: f32) -> f32 {
    let original = base;
    let mut power = p as u32;
    let mut value = 1.;
    while power > 0 {
        if power & 1 != 0 {
            value *= base
        }
        power >>= 1;
        base *= base;
    }
    value * (1. + (original - 1.) * (p - p.floor()))
}

pub(crate) fn lighting(words: &[[u32; 4]], center: Vec3, normal: Vec3) -> [f32; 4] {
    let kind = words[1][3];
    let row = |i: usize| words[i].map(f32::from_bits);
    if kind == 2 {
        return [1., 1., 1., 0.];
    }
    let [x, y, z, intensity] = row(17);
    let [r, g, b, p] = row(18);
    let [ambient, diffuse, specular, _] = row(19);
    let light = unit(Vec3::new(x, y, z) - if kind == 1 { center } else { Vec3::ZERO });
    let amount = light.dot(normal).clamp(0., 1.);
    let gloss = if amount > 0. && specular > 0. {
        let half = unit(light - Vec3::Z);
        pow_highlight(normal.dot(half).clamp(0., 1.), p) * specular * intensity
    } else {
        0.
    };
    let color = Vec3::new(r, g, b) * (diffuse * amount * intensity) + Vec3::splat(ambient);
    [color.x, color.y, color.z, gloss]
}

/// The finest level containing the rectangle touches at most four buckets.
/// Links encode both an object ID and its independent next pointer index.
pub(crate) fn insert(
    size: [u32; 2],
    heads: &mut [u32],
    id: u32,
    links: &mut [u32; 4],
    bounds: [u32; 4],
) {
    let [w, h] = size;
    let [x, y, r, b] = bounds;
    let mut shift = BASE_SHIFT;
    let mut start = 0;
    while (r - x).max(b - y) >= 1 << shift {
        start += w.div_ceil(1 << shift) * h.div_ceil(1 << shift);
        shift += 1;
    }
    let stride = w.div_ceil(1 << shift);
    let mut k = 0;
    for j in (y >> shift)..=(b >> shift) {
        for i in (x >> shift)..=(r >> shift) {
            let head = &mut heads[(start + j * stride + i) as usize];
            links[k] = *head;
            *head = 1 + 4 * id + k as u32;
            k += 1;
        }
    }
}

pub(crate) fn valid_scene(c: CardCamera, l: CardLighting, luminance: [f32; 3]) -> bool {
    if !(-1000.0..=1000.).contains(&c.distance)
        || ![c.focal_length, c.corner_focal]
            .into_iter()
            .all(|v| (10.0..=1000.).contains(&v))
        || !(0.0..=50.).contains(&l.intensity)
        || !(-100.0..=100.).contains(&l.depth)
        || !(0.0..=100.).contains(&l.sharpness)
        || ![l.ambient, l.diffuse, l.specular].into_iter().all(|v| (0.0..=2.).contains(&v))
        || !c
            .position
            .into_iter()
            .chain(c.rotation)
            .chain(c.corners.into_iter().flatten())
            .chain(l.position)
            .chain(l.color)
            .chain(luminance)
            .all(f32::is_finite)
    {
        return false;
    }
    true
}
pub(crate) fn pack_scene(
    words: &mut [[u32; 4]],
    camera: CardCamera,
    light: CardLighting,
    aspect: f32,
) {
    for (slot, row) in words[13..17].iter_mut().zip(matrix(camera, aspect)) {
        *slot = row.map(f32::to_bits);
    }
    let l = light;
    words[17] = [
        (l.position[0] / 256. - 0.5) * aspect,
        l.position[1] / 256. - 0.5,
        -l.depth,
        l.intensity * l.color[3],
    ]
    .map(f32::to_bits);
    words[18] = [l.color[0], l.color[1], l.color[2], l.sharpness].map(f32::to_bits);
    words[19] = [l.ambient, l.diffuse, l.specular, 0.].map(f32::to_bits);
}
