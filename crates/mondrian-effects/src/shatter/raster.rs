use super::{
    solids::{self, vertex, Body},
    *,
};
use crate::picture_sampling::{affine, sample};

struct Ray {
    origin: Vec3,
    dir: Vec3,
}
impl Ray {
    fn new(c: &ShatterControls, p: Vec2) -> Self {
        let uv = c.vector(10) * p.x + c.vector(11) * p.y;
        let (mut origin, mut dir) = (c.vector(9), c.vector(12));
        if c.words[9][3] != 0 {
            origin += uv;
        } else {
            dir += uv;
        }
        Self { origin, dir }
    }
}

struct Hit {
    key: (u32, u32),
    uv: Vec2,
    side: usize,
    normal: Vec3,
    wall: Vec2,
}

struct Scene<'a> {
    grade: &'a ShatterGrade,
    c: ShatterControls,
    primary: EffectFloatFrameView<'a>,
    textures: [Option<AuxiliaryFloatFrame<'a>>; 3],
    heads: Vec<u32>,
    bodies: Vec<Body>,
}

impl Scene<'_> {
    /// Intersect a ray with all half spaces in the unrotated prism.
    /// Face and side UVs are recovered before any perspective divide.
    fn hit(&self, id: u32, ray: &Ray) -> Option<Hit> {
        let c = &self.c;
        let [_, _, aspect, depth] = c.row(2);
        let tile = &self.grade.tiles()[id as usize];
        let b = &self.bodies[id as usize];
        let scale = Vec2::new(aspect, 1.);
        let o = b.local(ray.origin - b.center) + (b.pivot * scale).extend(0.);
        let d = b.local(ray.dir);
        let (mut enter, mut exit) = (-1e30_f32, 1e30_f32);
        let mut side = 0;
        let mut normal = -Vec3::Z;
        let mut anchor = Vec2::ZERO;
        let mut edge = Vec2::ZERO;
        if d.z.abs() < 1e-15 {
            if o.z.abs() > depth * 0.5 {
                return None;
            }
        } else {
            let z = scene::reciprocal(d.z);
            let front = (-depth * 0.5 - o.z) * z;
            let back = (depth * 0.5 - o.z) * z;
            enter = front.min(back);
            exit = front.max(back);
            if d.z < 0. {
                side = 2;
                normal = Vec3::Z;
            }
        }
        let n = tile[0][2] as usize;
        let mut hidden = false;
        let mut a = vertex(tile, 0) * scale;
        for j in 0..n {
            let next = vertex(tile, (j + 1) % n) * scale;
            let e = next - a;
            let inward = Vec2::new(-e.y, e.x);
            let distance = inward.dot(o.truncate() - a);
            let velocity = inward.dot(d.truncate());
            if velocity.abs() < 1e-15 {
                // Half-open edges give exactly one owner to coplanar samples.
                if distance < 0. || (distance == 0. && (e.y > 0. || (e.y == 0. && e.x < 0.))) {
                    return None;
                }
            } else {
                let t = -distance * scene::reciprocal(velocity);
                if velocity > 0. {
                    if t > enter {
                        enter = t;
                        side = 1;
                        hidden = b.internal & (1 << j) != 0;
                        normal = -inward.extend(0.);
                        anchor = a;
                        edge = e;
                    }
                } else {
                    exit = exit.min(t);
                }
            }
            if enter > exit {
                return None;
            }
            a = next;
        }
        if hidden || !(1e-5..=1e30).contains(&enter) || c.words[5][side] == Surface::Hidden as u32 {
            return None;
        }
        if c.vector(16).dot(ray.origin + ray.dir * enter) + c.row(16)[3] <= 1e-5 {
            return None;
        }
        let p = o + d * enter;
        let mut wall = Vec2::ZERO;
        let uv = if side == 1 {
            let along =
                (p.truncate() - anchor).dot(edge) * scene::reciprocal(edge.dot(edge).max(1e-20));
            wall = anchor + edge * along;
            Vec2::new(along, p.z * scene::reciprocal(depth.max(1e-20)) + 0.5)
        } else {
            Vec2::new(p.x * scene::reciprocal(aspect), p.y)
        };
        Some(Hit {
            key: ((enter.to_bits() + 8) >> 4, id),
            uv,
            side,
            wall,
            normal: scene::unit(b.world(normal)),
        })
    }

    fn shade(&self, h: &Hit) -> Vec4 {
        let c = &self.c;
        let mode = self.grade.settings.surfaces[h.side];
        let tint = Vec4::from_array(c.row(3));
        let mut color = match mode {
            Surface::Hidden => return Vec4::ZERO,
            Surface::Solid => tint.truncate().extend(1.),
            Surface::Original | Surface::TintedOriginal => sample(self.primary, h.uv, true),
            Surface::Layer | Surface::TintedLayer => {
                let source = self.textures[h.side].expect("validated face material");
                sample(source.frame, affine(source.transform, h.uv), true)
            }
        };
        if matches!(mode, Surface::TintedOriginal | Surface::TintedLayer) {
            color *= tint.truncate().extend(1.);
        }
        if matches!(
            mode,
            Surface::Solid | Surface::TintedOriginal | Surface::TintedLayer
        ) {
            color *= tint.w.clamp(0., 1.);
        }
        let body = &self.bodies[h.key.1 as usize];
        let light = scene::lighting(&c.words, body.center, h.normal);
        let rgb = color.truncate() * Vec3::from_slice(&light) + c.vector(18) * (color.w * light[3]);
        rgb.extend(color.w) * c.row(6)[3]
    }

    fn candidates(&self, x: u32, y: u32) -> impl Iterator<Item = u32> + '_ {
        let [width, height, ..] = self.c.words[0];
        let mut side = 1 << scene::BASE_SHIFT;
        let mut start = 0;
        let mut link = 0u32;
        std::iter::from_fn(move || {
            while link == 0 {
                if side == 0 {
                    return None;
                }
                let stride = width.div_ceil(side);
                let rows = height.div_ceil(side);
                link = self.heads[(start + y / side * stride + x / side) as usize];
                start += stride * rows;
                side = if rows == 1 && stride == 1 {
                    0
                } else {
                    side * 2
                };
            }
            let id = (link - 1) >> 2;
            link = self.bodies[id as usize].links[((link - 1) & 3) as usize];
            Some(id)
        })
    }

    // At a wall of an unmoved prism, the ray arrives from another
    // prism iff its point just before contact belongs to that prism.
    // Evaluate the one-sided limit instead of taking a finite step:
    // an actual gap may be thinner than a pixel, including at a T joint.
    fn backs_wall(&self, id: u32, point: Vec2, dir: Vec2) -> bool {
        if !self.bodies[id as usize].resting {
            return false;
        }
        let tile = &self.grade.tiles()[id as usize];
        let n = tile[0][2] as usize;
        let scale = Vec2::new(self.c.row(2)[2], 1.);
        let mut a = vertex(tile, n - 1) * scale;
        for j in 0..n {
            let b = vertex(tile, j) * scale;
            let edge = b - a;
            let inward = Vec2::new(-edge.y, edge.x);
            let d = inward.dot(point - a);
            let tolerance = 4. * f32::EPSILON * (edge.x.abs() + edge.y.abs() * scale.x);
            if d < -tolerance || (d <= tolerance && inward.dot(dir) > 0.) {
                return false;
            }
            a = b;
        }
        true
    }

    fn resolve<E>(
        &self,
        x: u32,
        y: u32,
        p: Vec2,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec4, E> {
        let ray = Ray::new(&self.c, p);
        let mut after = (0, 0);
        let mut result = Vec4::ZERO;
        let mut work = 0u32;
        let mut charge = || {
            work = work.wrapping_add(1);
            if work.is_multiple_of(512) {
                checkpoint()?;
            }
            Ok::<_, E>(())
        };
        loop {
            let mut best = None::<Hit>;
            let mut more = false;
            for id in self.candidates(x, y) {
                charge()?;
                if let Some(hit) = self.hit(id, &ray)
                    && hit.key > after
                {
                    more |= best.is_some();
                    if best.as_ref().is_none_or(|b| hit.key < b.key) {
                        best = Some(hit);
                    }
                }
            }
            let Some(hit) = best else { break };
            let mut internal = false;
            if hit.side == 1 && self.bodies[hit.key.1 as usize].resting {
                for other in self.candidates(x, y) {
                    charge()?;
                    if other != hit.key.1 && self.backs_wall(other, hit.wall, ray.dir.truncate()) {
                        internal = true;
                        break;
                    }
                }
            }
            if !internal {
                result += self.shade(&hit) * (1. - result.w);
            }
            if !more || result.w >= 1. {
                break;
            }
            after = hit.key;
        }
        Ok(result)
    }
}

pub(super) fn render<E: From<EffectFloatFrameError>>(
    primary: EffectFloatFrameView<'_>,
    sources: [Option<AuxiliaryFloatFrame<'_>>; 5],
    grade: &ShatterGrade,
    c: ShatterControls,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    checkpoint()?;
    let mut output = scene::reserve(primary.pixels().len())?;
    if c.direct() {
        for chunk in primary.pixels().chunks(4096) {
            checkpoint()?;
            output.extend_from_slice(chunk);
        }
        return Ok(output);
    }
    let [w, h, ..] = c.words[0];
    let groups = solids::components(&c, grade, sources[0], checkpoint)?;
    let mut heads = scene::reserve(c.head_count() as usize)?;
    while heads.len() < c.head_count() as usize {
        checkpoint()?;
        heads.resize((heads.len() + 4096).min(c.head_count() as usize), 0u32);
    }
    let mut bodies = scene::reserve(grade.tiles().len())?;
    // A late release can scan all retained force samples per piece.
    let checkpoint_interval = (4096 / grade.history().len()).clamp(1, 64);
    for (i, cell) in grade.tiles().iter().enumerate() {
        if i.is_multiple_of(checkpoint_interval) {
            checkpoint()?;
        }
        let mut body = Body::default();
        if let Some(b) = solids::body(&c, grade, i, &groups, sources[1])
            && let Some(rect) = b.bounds(&c, cell)
        {
            body = b;
            scene::insert([w, h], &mut heads, i as u32, &mut body.links, rect);
        }
        bodies.push(body);
    }
    let picture = Scene {
        grade,
        c,
        primary,
        textures: [sources[2], sources[3], sources[4]],
        heads,
        bodies,
    };
    let inv = Vec2::from_slice(&c.row(2));
    for y in 0..h {
        for x in 0..w {
            if x.is_multiple_of(128) {
                checkpoint()?;
            }
            let mut total = Vec4::ZERO;
            for oy in [0.25, 0.75] {
                for ox in [0.25, 0.75] {
                    let p = Vec2::new(x as f32 + ox, y as f32 + oy) * inv;
                    total += picture.resolve(x, y, p, checkpoint)? * 0.25;
                }
            }
            output.push(if total.w > 0. {
                let rgb = (total.truncate() / total.w)
                    .clamp(Vec3::splat(-f32::MAX), Vec3::splat(f32::MAX));
                rgb.extend(total.w.min(1.)).to_array()
            } else {
                [0.; 4]
            });
        }
    }
    Ok(output)
}
