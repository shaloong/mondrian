//! Plane equations and acceleration structure. Keep the arithmetic tree
//! shared with the compute kernel, including angle reduction and ties.
use super::{CardDanceControls, BASE_SHIFT};
use glam::{Vec2, Vec3};

/// Fixed evaluation avoids backend-dependent reciprocal rounding at shared edges.
pub(super) fn reciprocal(v: f32) -> f32 {
    let x = v.abs();
    let mut r = f32::from_bits(0x7ef3_11c3u32.wrapping_sub(x.to_bits()));
    for _ in 0..4 {
        r *= 2. - x * r
    }
    r.copysign(v)
}
fn unit(v: Vec3) -> Vec3 {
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

fn rotation(degrees: f32) -> Vec2 {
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
fn rotate(mut v: Vec3, axis: usize, r: Vec2) -> Vec3 {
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

fn lighting(c: &CardDanceControls, center: Vec3, normal: Vec3) -> [f32; 4] {
    let kind = c.words[1][3];
    if kind == 2 {
        return [1., 1., 1., 0.];
    }
    let [x, y, z, intensity] = c.row(17);
    let [r, g, b, p] = c.row(18);
    let [ambient, diffuse, specular, _] = c.row(19);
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

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub(super) struct Card {
    pub u: [f32; 4],
    pub v: [f32; 4],
    pub w: [f32; 4],
    pub depth: [f32; 4],
    pub light: [f32; 4],
    pub next: [u32; 4],
}
const _: () = assert!(size_of::<Card>() as u64 == super::CARD_BYTES);

/// Inclusive pixel rectangle. A plane crossing the near clip is assigned
/// conservatively to the root. Inverse sampling clips fragments exactly.
fn bounds(c: &CardDanceControls, a: Vec3, b: Vec3, p: Vec3) -> Option<[u32; 4]> {
    let [w, h, ..] = c.words[0];
    let d = Vec2::new(w as f32, h as f32);
    let mut lo = Vec2::splat(f32::MAX);
    let mut hi = Vec2::splat(-f32::MAX);
    let mut behind = 0;
    for (x, y) in [(-0.5, -0.5), (0.5, -0.5), (-0.5, 0.5), (0.5, 0.5)] {
        let q = p + a * x + b * y;
        if q.z <= 1e-5 {
            behind += 1;
            continue;
        }
        let r = q.truncate() * reciprocal(q.z) * d;
        lo = lo.min(r);
        hi = hi.max(r);
    }
    if behind == 4 {
        return None;
    }
    if behind != 0 {
        return Some([0, 0, w - 1, h - 1]);
    }
    lo -= Vec2::ONE;
    hi += Vec2::ONE;
    if hi.x < 0. || hi.y < 0. || lo.x >= d.x || lo.y >= d.y {
        return None;
    }
    Some([
        lo.x as u32,
        lo.y as u32,
        (hi.x as u32).min(w - 1),
        (hi.y as u32).min(h - 1),
    ])
}

/// The finest level containing the rectangle touches at most four buckets.
/// Links encode both an object ID and its independent next pointer index.
pub(super) fn insert(
    c: &CardDanceControls,
    heads: &mut [u32],
    id: u32,
    card: &mut Card,
    bounds: [u32; 4],
) {
    let [w, h, ..] = c.words[0];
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
            card.next[k] = *head;
            *head = 1 + 4 * id + k as u32;
            k += 1;
        }
    }
}

pub(super) fn project(
    c: &CardDanceControls,
    uv: Vec2,
    inputs: [[f32; 4]; 2],
) -> Option<(Card, [u32; 4])> {
    let [_, angles, order, _] = c.words[1];
    let [_, dy, aspect, spacing] = c.row(2);
    let luma = Vec3::from_slice(&c.row(4));
    let raw: [f32; 8] = std::array::from_fn(|i| {
        let [m, b, source, _] = c.words[i + 5];
        let value = if source == 0 {
            0.
        } else {
            let map = inputs[((source - 1) / 5) as usize];
            let channel = (source - 1) % 5;
            if channel == 0 {
                luma.dot(Vec3::from_slice(&map))
            } else {
                map[channel as usize - 1]
            }
        };
        f32::from_bits(m) * value.clamp(0., 1.) + f32::from_bits(b)
    });
    let delta = Vec3::new(raw[0] * spacing, raw[1] * dy, raw[2] * dy);
    let scale = Vec3::new(raw[6], raw[7], 1.);
    if scale.x == 0. || scale.y == 0. {
        return None;
    }
    let mut plane = [Vec3::X * spacing, Vec3::Y * dy, Vec3::ZERO];
    for n in 0..3 {
        match (order >> (2 * n)) & 3 {
            0 => {
                for col in &mut plane {
                    *col *= scale
                }
            }
            1 => {
                for i in 0..3 {
                    let axis = ((angles >> (2 * i)) & 3) as usize;
                    let r = rotation(raw[axis + 3]);
                    for col in &mut plane {
                        *col = rotate(*col, axis, r)
                    }
                }
            }
            _ => plane[2] += delta,
        }
    }
    plane[2] += Vec3::new((uv.x - 0.5) * aspect, uv.y - 0.5, 0.);
    let map = |col: Vec3, offset: f32| {
        let row = |i| {
            let r = c.row(i);
            Vec3::from_slice(&r).dot(col) + r[3] * offset
        };
        Vec3::new(row(13), row(14), row(15))
    };
    let a = map(plane[0], 0.);
    let b = map(plane[1], 0.);
    let p = map(plane[2], 1.);
    let determinant = a.cross(b).dot(p);
    if !(1e-18..=1e30).contains(&determinant.abs()) {
        return None;
    }
    let bounds = bounds(c, a, b, p)?;
    let r = reciprocal(determinant);
    let u = b.cross(p) * r;
    let v = p.cross(a) * r;
    let w = a.cross(b) * r;
    let depth_row = c.row(16);
    let distance = Vec3::from_slice(&depth_row);
    let depth = u * distance.dot(plane[0])
        + v * distance.dot(plane[1])
        + w * (distance.dot(plane[2]) + depth_row[3]);
    let normal = unit(plane[0].cross(plane[1])) * if determinant > 0. { -1. } else { 1. };
    let light = lighting(c, plane[2], normal);
    let card = Card {
        u: u.extend(uv.x).to_array(),
        v: v.extend(uv.y).to_array(),
        w: w.extend(f32::from(determinant < 0.)).to_array(),
        depth: depth.extend(0.).to_array(),
        light,
        next: [0; 4],
    };
    Some((card, bounds))
}
