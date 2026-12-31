use super::*;
use crate::{
    picture_sampling::{affine, sample},
    AuxiliaryFloatFrame, EffectFloatFrameError, EffectFloatFrameView,
};
use glam::{Vec3, Vec4};

pub fn foam_frame_f32(
    primary: EffectFloatFrameView<'_>,
    sources: &[Option<AuxiliaryFloatFrame<'_>>],
    grade: &FoamGrade,
) -> Result<Vec<[f32; 4]>, crate::EffectFloatExecutionError> {
    primary.validate()?;
    for s in sources.iter().flatten() {
        s.frame.validate()?
    }
    apply_controlled(primary, sources, grade, &mut || Ok(()))
}

struct Draw<'a> {
    tiles: FoamTiles,
    sources: [Option<AuxiliaryFloatFrame<'a>>; 3],
}

impl Draw<'_> {
    fn advection(&self, p: Vec2) -> Vec2 {
        let Some(src) = self.sources[2] else { return p };
        let grid = self.tiles.row(2);
        let l = self.tiles.row(3);
        let fit = Vec2::from_slice(&self.tiles.row(6));
        let half = Vec2::splat(0.5);
        let center = (p * Vec2::from_slice(&grid) - half) * fit + half;
        let step = Vec2::from_slice(&grid) * fit;
        let light = |uv| {
            let px = sample(src.frame, affine(src.transform, uv), true);
            (px.x * l[0] + px.y * l[1]) + px.z * l[2]
        };
        let dx = Vec2::new(step.x, 0.);
        let dy = Vec2::new(0., step.y);
        let gradient = Vec2::new(
            light(center + dx) - light(center - dx),
            light(center + dy) - light(center - dy),
        );
        p - (gradient * l[3]).clamp(-Vec2::ONE, Vec2::ONE) * Vec2::new(grid[2], grid[3])
    }

    // All values except the geometric material color remain associated until
    // the final output. Invisible texels in either image cannot tint the rim.
    fn shade(&self, index: usize, p: Vec2) -> Vec4 {
        let [d, style] = self.tiles.discs[index];
        let q = (p - Vec2::from_slice(&d)) * Vec2::new(d[2], d[3]);
        let r2 = q.x * q.x + q.y * q.y;
        if r2 >= 1. {
            return Vec4::ZERO;
        }
        let uv = Vec2::new(
            q.x * style[0] + q.y * style[1],
            q.y * style[0] - q.x * style[1],
        );
        let tint = self.tiles.row(4);
        let [rim, shine, film, contrast] = self.tiles.row(5);
        let spot = uv + Vec2::new(0.32, 0.42);
        let spec = (1. - 12. * (spot.x * spot.x + spot.y * spot.y)).max(0.);
        let highlight = spec * spec * shine;
        let edge = (r2 * r2) * (r2 * r2);
        let modulation = film * (r2 - 0.5);
        let opacity = ((tint[3] + edge * rim) + highlight).min(1.)
            * style[2]
            * ((1. - r2) * style[3]).min(1.);
        let mut rgb = Vec3::from_slice(&tint) * (1. - uv.y * contrast)
            + Vec3::new(modulation, -0.5 * modulation, -modulation)
            + Vec3::splat(highlight);
        let mut alpha = opacity;
        if let Some(src) = self.sources[0] {
            let pixel = sample(
                src.frame,
                affine(src.transform, uv * 0.5 + Vec2::splat(0.5)),
                true,
            );
            rgb *= pixel.truncate();
            alpha *= pixel.w;
        }
        rgb *= opacity;
        let [_, _, reflection, mix] = self.tiles.row(6);
        if reflection > 0. {
            let env = if let Some(src) = self.sources[1] {
                let at = q * (1. - 0.5 * r2) + Vec2::splat(0.5);
                sample(src.frame, affine(src.transform, at), true)
            } else {
                Vec3::splat(1. - 0.5 * (q.y + 1.)).extend(1.)
            };
            let weight = reflection * (0.25 + 0.75 * edge);
            rgb = rgb * (1. - (mix * weight) * env.w) + env.truncate() * (weight * alpha);
        }
        rgb.extend(alpha)
    }

    fn pixel(&self, x: u32, y: u32, src: [f32; 4]) -> [f32; 4] {
        let [_, _, nx, blend] = self.tiles.uniform[0];
        let bin = (y / projection::TILE * nx + x / projection::TILE) as usize;
        let ids = &self.tiles.bins;
        let mut foam = Vec4::ZERO;
        if ids[bin] != ids[bin + 1] {
            let mut p = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
            if self.tiles.uniform[1][2] != 0 {
                p = self.advection(p)
            }
            for &i in &ids[ids[bin] as usize..ids[bin + 1] as usize] {
                let layer = self.shade(i as usize, p);
                foam = layer + foam * (1. - layer.w);
            }
        }
        if blend != Blend::Isolate as u32 {
            if foam.w <= 0. {
                return src;
            }
            let alpha = src[3].clamp(0., 1.);
            let keep = if blend == Blend::Add as u32 {
                1.
            } else {
                1. - foam.w
            };
            let rgb = foam.truncate() + Vec3::from_slice(&src) * (alpha * keep);
            foam = rgb.extend(foam.w + alpha * (1. - foam.w));
        }
        if foam.w > 0. {
            (foam.truncate() / foam.w).extend(foam.w).to_array()
        } else {
            [0.; 4]
        }
    }
}

pub(crate) fn apply_controlled<E: From<FoamError> + From<EffectFloatFrameError>>(
    primary: EffectFloatFrameView<'_>,
    sources: &[Option<AuxiliaryFloatFrame<'_>>],
    grade: &FoamGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let sources: &[_; 3] = sources.try_into().map_err(|_| FoamError::Sources)?;
    let extent = primary.extent();
    if extent.is_empty() {
        return Ok(Vec::new());
    }
    checkpoint()?;
    let tiles = grade.tiles(
        extent,
        primary.sampling(),
        sources.map(|s| s.map(|a| (a.frame.extent(), a.frame.sampling(), a.transform))),
    )?;
    let draw = Draw { tiles, sources: *sources };
    let mut out = Vec::new();
    out.try_reserve_exact(primary.pixels().len())
        .map_err(|_| FoamError::Allocation)?;
    for (y, row) in primary.pixels().chunks_exact(extent.width() as usize).enumerate() {
        checkpoint()?;
        for (x, &src) in row.iter().enumerate() {
            if x != 0 && x % 512 == 0 {
                checkpoint()?;
            }
            out.push(draw.pixel(x as u32, y as u32, src));
        }
    }
    Ok(out)
}
