//! Connectivity and motion. Label grouping runs only for a custom source.
//! Integer center sums are at most 400² × 399, independent of image size.
use super::*;
use crate::picture_sampling::{affine, sample};

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(super) struct Group {
    parent: u32,
    label: u32,
    x: u32,
    y: u32,
    count: u32,
}
pub const GROUP_BYTES: u64 = size_of::<Group>() as u64;

fn root(groups: &mut [Group], mut i: usize) -> usize {
    loop {
        let next = groups[i].parent as usize;
        if next == i {
            return i;
        }
        groups[i].parent = groups[next].parent;
        i = next;
    }
}

pub(super) fn components<E: From<EffectFloatFrameError>>(
    c: &ShatterControls,
    grade: &ShatterGrade,
    custom: Option<AuxiliaryFloatFrame<'_>>,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<Group>, E> {
    if c.words[0][3] == 0 {
        return Ok(Vec::new());
    }
    components_for(
        grade,
        custom.expect("validated custom fracture input"),
        c.row(8),
        &[],
        checkpoint,
    )
}

pub(super) fn components_for<E: From<EffectFloatFrameError>>(
    grade: &ShatterGrade,
    map: AuxiliaryFloatFrame<'_>,
    mapping: [f32; 4],
    frozen: &[Event],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<Group>, E> {
    let n = grade.partition.resolution as usize;
    let mut groups = scene::reserve(n * n)?;
    let size = map.frame.extent();
    let dims = Vec2::new(size.width() as f32, size.height() as f32);
    let [x, y, cos, sin] = mapping;
    for (i, t) in grade.tiles().iter().enumerate() {
        if i.is_multiple_of(512) {
            checkpoint()?;
        }
        if frozen.get(i).is_some_and(|packet| packet[0][3] != 0.) {
            // Detached cells are holes, never candidates for a new union.
            groups.push(Group {
                parent: i as u32,
                label: u32::MAX,
                ..Default::default()
            });
            continue;
        }
        let d = Vec2::from_slice(&t[0]) - Vec2::new(x, y);
        let uv = Vec2::new(d.x * cos + d.y * sin, d.y * cos - d.x * sin) + Vec2::splat(0.5);
        let p = (affine(map.transform, uv) * dims)
            .clamp(Vec2::ZERO, dims - Vec2::ONE)
            .as_uvec2();
        let color = map.frame.pixels()[p.y as usize * size.width() as usize + p.x as usize];
        let byte = |v: f32| (v.clamp(0., 1.) * 255. + 0.5) as u32;
        let label = if color[3] <= 0. || color.iter().any(|v| !v.is_finite()) {
            0x1000000
        } else {
            byte(color[0]) | (byte(color[1]) << 8) | (byte(color[2]) << 16)
        };
        groups.push(Group { parent: i as u32, label, ..Default::default() });
        for (valid, offset) in [(!i.is_multiple_of(n), 1), (i >= n, n)] {
            if valid && groups[i - offset].label == label {
                let a = root(&mut groups, i);
                let b = root(&mut groups, i - offset);
                groups[a.max(b)].parent = a.min(b) as u32;
            }
        }
    }
    for i in 0..groups.len() {
        if i.is_multiple_of(512) {
            checkpoint()?;
        }
        let id = root(&mut groups, i);
        groups[i].parent = id as u32;
        let g = &mut groups[id];
        g.count += 1;
        g.x += (i % n) as u32;
        g.y += (i / n) as u32;
    }
    Ok(groups)
}

#[derive(Debug, Default, Clone, Copy)]
#[repr(C)]
pub(super) struct Body {
    pub axes: [Vec3; 3],
    pub center: Vec3,
    pub pivot: Vec2,
    pub internal: u32,
    pub resting: bool,
    pub links: [u32; 4],
}
pub const BODY_BYTES: u64 = 80;
impl Body {
    pub fn local(&self, v: Vec3) -> Vec3 {
        Vec3::from_array(self.axes.map(|a| a.dot(v)))
    }
    pub fn world(&self, v: Vec3) -> Vec3 {
        self.axes[0] * v.x + self.axes[1] * v.y + self.axes[2] * v.z
    }

    pub fn bounds(&self, c: &ShatterControls, cell: &[[f32; 4]; 5]) -> Option<[u32; 4]> {
        let [w, h, ..] = c.words[0];
        let size = Vec2::new(w as f32, h as f32);
        let [_, _, aspect, depth] = c.row(2);
        let mut lo = Vec2::splat(f32::MAX);
        let mut hi = -lo;
        let mut front = false;
        let mut back = false;
        let mut max_distance = Vec4::splat(-f32::MAX);
        let mut max_coord = 1_f32;
        for i in 0..cell[0][2] as usize {
            let p = (vertex(cell, i) - self.pivot) * Vec2::new(aspect, 1.);
            for z in [-0.5 * depth, 0.5 * depth] {
                let point = self.center + self.world(p.extend(z));
                let q =
                    Vec3::from_array([13, 14, 15].map(|i| c.vector(i).dot(point) + c.row(i)[3]));
                max_distance = max_distance.max(Vec4::new(q.x, q.y, q.z - q.x, q.z - q.y));
                max_coord = max_coord.max(point.abs().max_element());
                if q.z <= 1e-5 {
                    back = true;
                    continue;
                }
                front = true;
                let pixel = q.truncate() * scene::reciprocal(q.z) * size;
                lo = lo.min(pixel);
                hi = hi.max(pixel);
            }
        }
        if !front {
            return None;
        }
        if back {
            // Homogeneous side distances are affine before division. If
            // every corner fails one side, a convex prism cannot intersect
            // the viewport, even where its projection crosses infinity.
            // Pad for cancellation in both projected terms.
            let magnitude = (13..=15)
                .map(|i| Vec4::from_array(c.row(i)).abs().max_element())
                .fold(1_f32, f32::max);
            let margin = 32. * f32::EPSILON * max_coord * magnitude;
            if max_distance.min_element() < -margin {
                return None;
            }
            return Some([0, 0, w - 1, h - 1]);
        }
        lo -= Vec2::ONE;
        hi += Vec2::ONE;
        if hi.min_element() < 0. || lo.x >= size.x || lo.y >= size.y {
            return None;
        }
        Some([
            lo.x as u32,
            lo.y as u32,
            (hi.x as u32).min(w - 1),
            (hi.y as u32).min(h - 1),
        ])
    }
}

pub(super) fn vertex(tile: &[[f32; 4]; 5], i: usize) -> Vec2 {
    Vec2::from_slice(&tile[1 + i / 2][2 * (i & 1)..])
}

fn seed(mut n: u32) -> f32 {
    n = (n ^ (n >> 16)).wrapping_mul(0x7feb352d);
    n = (n ^ (n >> 15)).wrapping_mul(0x846ca68b);
    ((n ^ (n >> 16)) & 65535) as f32 * (1. / 32768.) - 1.
}

pub(super) fn impact(e: &Event, uv: Vec2, aspect: f32, luma: Option<f32>) -> Option<Vec3> {
    if let Some(m) = luma
        && (if e[2][3] == 0. { m } else { 1. - m }) > e[2][2]
    {
        return None;
    }
    let mut applied = false;
    let mut v = Vec3::ZERO;
    for (&[x, y, z, r], strength) in e[..2].iter().zip(e[2]) {
        let d = Vec3::new((uv.x - x) * aspect, uv.y - y, -z);
        let dist = d.dot(d);
        if strength == 0. || dist >= r * r {
            continue;
        }
        let axis = if dist <= 1e-20 {
            -Vec3::Z
        } else {
            scene::unit(d)
        };
        v += axis * (strength * (1. - dist * scene::reciprocal(r * r)));
        applied = true;
    }
    applied.then_some(v)
}

pub(super) fn piece(
    grade: &ShatterGrade,
    index: usize,
    groups: &[Group],
    fixed_white: bool,
) -> (Vec2, u32, bool, u32) {
    let n = grade.partition.resolution as usize;
    if !groups.is_empty() {
        let id = groups[index].parent;
        let g = groups[id as usize];
        let inv = scene::reciprocal(g.count as f32);
        let uv = (Vec2::new(g.x as f32, g.y as f32) * inv + Vec2::splat(0.5))
            * scene::reciprocal(n as f32);
        let pinned = g.label == 0x1000000 || (g.label == 0xffffff && fixed_white);
        let mut hidden = 0;
        for (bit, (valid, j)) in [
            (index >= n, index.wrapping_sub(n)),
            (index % n + 1 < n, index + 1),
            (index + n < n * n, index + n),
            (!index.is_multiple_of(n), index.wrapping_sub(1)),
        ]
        .into_iter()
        .enumerate()
        {
            if valid && groups[j].parent == id {
                hidden |= 1 << bit;
            }
        }
        (uv, id, pinned, hidden)
    } else {
        (
            Vec2::from_slice(&grade.tiles()[index][0]),
            index as u32,
            false,
            0,
        )
    }
}

pub(super) fn body(
    c: &ShatterControls,
    grade: &ShatterGrade,
    index: usize,
    groups: &[Group],
    gradient: Option<AuxiliaryFloatFrame<'_>>,
) -> Option<Body> {
    let [_, _, aspect, depth] = c.row(2);
    let (uv, id, internal, release) = if let Some(frozen) = grade.frozen_releases() {
        let [impulse, [x, y, id, mask], _, time] = frozen[index];
        (
            Vec2::new(x, y),
            id as u32,
            mask as u32,
            (impulse[3] != 0.).then(|| (Vec3::from_slice(&impulse), time)),
        )
    } else {
        let (uv, id, pinned, internal) = piece(grade, index, groups, grade.settings.fixed_white);
        let luma = gradient.map(|g| {
            let pixel = sample(g.frame, affine(g.transform, uv), false);
            pixel.truncate().dot(c.vector(4)).clamp(0., 1.)
        });
        let release = if pinned {
            None
        } else {
            grade.events.iter().find_map(|e| impact(e, uv, aspect, luma).map(|v| (v, e[3])))
        };

        (uv, id, internal, release)
    };
    if matches!(
        (grade.settings.render, release.is_some()),
        (RenderMode::Fixed, true) | (RenderMode::Detached, false)
    ) {
        return None;
    }
    let mut axes = [Vec3::X, Vec3::Y, Vec3::Z];
    let mut center = Vec3::new((uv.x - 0.5) * aspect, uv.y - 0.5, depth * 0.5);
    let original = center;
    if let Some((v, [travel, fall, ..])) = release {
        let [speed, jitter, mass, _] = c.row(6);
        let random = Vec3::new(seed(3 * id + 1), seed(3 * id + 2), seed(3 * id + 3));
        let scale = scene::reciprocal(1. + (random.z * mass) * 0.9);
        let force = (v + random * (jitter * v.abs().max_element())) * scale;
        center += force * travel + c.vector(7) * fall;
        let turn = match grade.settings.tumble {
            Tumble::Random => scene::unit(random),
            Tumble::X => Vec3::X,
            Tumble::Y => Vec3::Y,
            Tumble::Z => Vec3::Z,
            Tumble::Xy => scene::unit(Vec3::new(random.x, random.y, 0.)),
            Tumble::Xz => scene::unit(Vec3::new(random.x, 0., random.z)),
            Tumble::Yz => scene::unit(Vec3::new(0., random.y, random.z)),
            Tumble::Tangential => scene::unit(Vec3::new(-force.y, force.x, 0.)),
        };
        let turns = turn * ((speed * 360.) * travel);
        for i in 0..3 {
            let cs = scene::rotation(turns[i]);
            for axis in &mut axes {
                *axis = scene::rotate(*axis, i, cs);
            }
        }
    }
    // At rest, the intact sheet has exactly four outer walls. With a
    // translucent face, rendering internal walls creates opaque grid seams.
    let mut internal = internal;
    if c.words[31][1] != 0 && grade.settings.render == RenderMode::All {
        let tile = &grade.tiles()[index];
        let n = tile[0][2] as usize;
        for i in 0..n {
            let a = vertex(tile, i);
            let b = vertex(tile, (i + 1) % n);
            if !(0..2).any(|k| a[k] == b[k] && (a[k] == 0. || a[k] == 1.)) {
                internal |= 1 << i;
            }
        }
    }
    let resting = center == original && axes == [Vec3::X, Vec3::Y, Vec3::Z];
    Some(Body {
        axes,
        center,
        pivot: uv,
        internal,
        resting,
        links: [0; 4],
    })
}
