//! Rasterization from a hierarchy of sparse linked bins. Depth peeling
//! orders translucent layers independently of parallel insertion order.
use super::{
    project::{self, reciprocal, Card},
    *,
};
use glam::{Vec2, Vec3, Vec4};

fn sample(frame: EffectFloatFrameView<'_>, uv: Vec2, associated: bool) -> Vec4 {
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

fn affine(t: [f32; 6], p: Vec2) -> Vec2 {
    let [a, b, c, d, e, f] = t;
    Vec2::new((a * p.x + b * p.y) + c, (d * p.x + e * p.y) + f)
}

struct Scene<'a> {
    primary: EffectFloatFrameView<'a>,
    back: Option<AuxiliaryFloatFrame<'a>>,
    controls: CardDanceControls,
    heads: Vec<u32>,
    cards: Vec<Card>,
}
#[derive(Clone, Copy)]
struct Hit {
    key: (u32, u32),
    local: Vec2,
}

fn dot(row: [f32; 4], p: Vec3) -> f32 {
    Vec3::from_slice(&row).dot(p)
}
fn hit(card: &Card, id: u32, p: Vec3) -> Option<Hit> {
    let w = dot(card.w, p);
    if w <= 0. || w > 1e5 {
        return None;
    }
    let uv = Vec2::new(dot(card.u, p), dot(card.v, p));
    let border = w * 0.5;
    if uv.min_element() < -border || uv.max_element() >= border {
        return None;
    }
    let scale = reciprocal(w);
    let distance = dot(card.depth, p) * scale;
    if !(1e-5..=1e30).contains(&distance) {
        return None;
    }
    // Four low mantissa bits form one tie interval for coplanar faces.
    Some(Hit {
        key: ((distance.to_bits() + 8) >> 4, id),
        local: uv * scale,
    })
}
impl Scene<'_> {
    fn shade(&self, h: Hit) -> Vec4 {
        let card = &self.cards[h.key.1 as usize];
        let back = self.back.filter(|_| card.w[3] > 0.);
        let size = back.map_or(self.primary, |s| s.frame).extent();
        let step = Vec2::from_slice(&self.controls.row(2));
        let texel = Vec2::new(
            reciprocal(size.width() as f32),
            reciprocal(size.height() as f32),
        );
        // Filtering must not bleed adjacent source cells into a moving edge.
        let limit = (step - texel).max(Vec2::ZERO) * 0.5;
        let uv = Vec2::new(card.u[3], card.v[3]) + (h.local * step).clamp(-limit, limit);
        let color = match back {
            Some(back) => sample(back.frame, affine(back.transform, uv), true),
            _ => sample(self.primary, uv, true),
        };
        let rgb = color.truncate() * Vec3::from_slice(&card.light)
            + Vec3::from_slice(&self.controls.row(18)) * (color.w * card.light[3]);
        rgb.extend(color.w)
    }

    fn resolve<E>(
        &self,
        x: u32,
        y: u32,
        p: Vec3,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec4, E> {
        let [w, h, ..] = self.controls.words[0];
        let mut after = (0, 0);
        let mut result = Vec4::ZERO;
        let mut work = 0u32;
        loop {
            let mut best = None::<Hit>;
            let mut more = false;
            let mut start = 0;
            let mut shift = BASE_SHIFT;
            loop {
                let side = 1 << shift;
                let stride = w.div_ceil(side);
                let rows = h.div_ceil(side);
                let mut head = self.heads[(start + (y >> shift) * stride + (x >> shift)) as usize];
                while head != 0 {
                    let id = (head - 1) >> 2;
                    let card = &self.cards[id as usize];
                    head = card.next[((head - 1) & 3) as usize];
                    work = work.wrapping_add(1);
                    if work.is_multiple_of(1024) {
                        checkpoint()?
                    }
                    if let Some(found) = hit(card, id, p)
                        && found.key > after
                    {
                        more |= best.is_some();
                        if best.is_none_or(|h| found.key < h.key) {
                            best = Some(found)
                        }
                    }
                }
                if rows == 1 && stride == 1 {
                    break;
                }
                start += rows * stride;
                shift += 1;
            }
            let Some(found) = best else { break };
            result += self.shade(found) * (1. - result.w);
            if !more || result.w >= 1. {
                break;
            }
            after = found.key;
        }
        Ok(result)
    }
}

fn reserve<T>(n: usize) -> Result<Vec<T>, EffectFloatFrameError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(n)
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable {
            required_bytes: n.saturating_mul(size_of::<T>()),
        })?;
    Ok(values)
}

pub(super) fn render<E: From<EffectFloatFrameError>>(
    primary: EffectFloatFrameView<'_>,
    sources: [Option<AuxiliaryFloatFrame<'_>>; 3],
    controls: CardDanceControls,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    checkpoint()?;
    let mut output = reserve(primary.pixels().len())?;
    if controls.identity() {
        for block in primary.pixels().chunks(4096) {
            checkpoint()?;
            output.extend_from_slice(block)
        }
        return Ok(output);
    }
    let [width, height, cols, rows] = controls.words[0];
    let mut heads = reserve(controls.heads as usize)?;
    while heads.len() < controls.heads as usize {
        checkpoint()?;
        heads.resize((heads.len() + 8192).min(controls.heads as usize), 0u32);
    }
    let mut cards = reserve(controls.cells() as usize)?;
    let step = Vec2::from_slice(&controls.row(2));
    for j in 0..rows {
        for i in 0..cols {
            let id = j * cols + i;
            if id.is_multiple_of(128) {
                checkpoint()?
            }
            let uv = (Vec2::new(i as f32, j as f32) + Vec2::splat(0.5)) * step;
            let inputs = std::array::from_fn(|i| {
                sources[i + 1].map_or([0.; 4], |s| {
                    sample(s.frame, affine(s.transform, uv), false).to_array()
                })
            });
            let card = if let Some((mut card, bounds)) = project::project(&controls, uv, inputs) {
                project::insert(&controls, &mut heads, id, &mut card, bounds);
                card
            } else {
                Card::default()
            };
            cards.push(card);
        }
    }
    let scene = Scene { primary, back: sources[0], controls, heads, cards };
    let inv = Vec2::from_slice(&controls.row(3));
    for y in 0..height {
        for x in 0..width {
            if x.is_multiple_of(128) {
                checkpoint()?
            }
            let mut total = Vec4::ZERO;
            for oy in [0.25, 0.75] {
                for ox in [0.25, 0.75] {
                    let p = Vec2::new(x as f32 + ox, y as f32 + oy) * inv;
                    total += scene.resolve(x, y, p.extend(1.), checkpoint)? * 0.25;
                }
            }
            let rgba = if total.w > 0. {
                let rgb = (total.truncate() / total.w)
                    .clamp(Vec3::splat(-f32::MAX), Vec3::splat(f32::MAX));
                rgb.extend(total.w.min(1.))
            } else {
                Vec4::ZERO
            };
            output.push(rgba.to_array());
        }
    }
    Ok(output)
}
