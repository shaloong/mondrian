//! CPU reference. Height filtering and energy reduction use integer
//! arithmetic so the answer is independent of thread or draw order.

use super::{
    raster_len, CausticsControls as Controls, CausticsError as Error, CausticsGrade, CausticsRaster,
};
use crate::{AuxiliaryFloatFrame, EffectFloatFrameError, EffectFloatFrameView};
use glam::{Vec2, Vec3, Vec4};

fn mapped(rows: [[f32; 4]; 2], p: Vec2) -> Vec2 {
    Vec2::from_array(rows.map(|[a, b, t, _]| (a * p.x + b * p.y + t).clamp(-1e9, 1e9)))
}

fn resolve(index: i32, size: i32, mode: u32) -> Option<usize> {
    let i = match mode {
        0 => index.clamp(0, size - 1),
        1 if !(0..size).contains(&index) => return None,
        1 => index,
        2 => index.rem_euclid(size),
        _ => {
            let offset = index.rem_euclid(size * 2);
            offset.min(size * 2 - 1 - offset)
        }
    };
    Some(i as usize)
}

fn sample(frame: EffectFloatFrameView<'_>, matrix: [[f32; 4]; 2], p: Vec2) -> Vec4 {
    let xy = mapped(matrix, p);
    let origin = xy.floor();
    let offset = xy - origin;
    let [x, y] = origin.as_ivec2().to_array();
    let mode = matrix[0][3] as u32;
    let width = frame.extent().width() as i32;
    let height = frame.extent().height() as i32;
    let mut value = Vec4::ZERO;
    for (j, wy) in [(y, 1. - offset.y), (y + 1, offset.y)] {
        if wy == 0. {
            continue;
        }
        let Some(row) = resolve(j, height, mode) else {
            continue;
        };
        for (i, wx) in [(x, 1. - offset.x), (x + 1, offset.x)] {
            if wx == 0. {
                continue;
            }
            let Some(column) = resolve(i, width, mode) else {
                continue;
            };
            let [r, g, b, a] = frame.pixels()[row * width as usize + column];
            let alpha = a.clamp(0., 1.) * (wx * wy);
            if alpha > 0. {
                value += Vec4::new(r, g, b, 1.) * alpha;
            }
        }
    }
    value
}

fn bottom(frame: EffectFloatFrameView<'_>, controls: &Controls, p: Vec2) -> Vec4 {
    let [rx, ry, _, _] = controls.sampling;
    if rx == 0. && ry == 0. {
        return sample(frame, controls.bottom, p);
    }
    let mut value = Vec4::ZERO;
    for (j, wy) in [(-ry, 0.25), (0., 0.5), (ry, 0.25)] {
        for (i, wx) in [(-rx, 0.25), (0., 0.5), (rx, 0.25)] {
            value += sample(frame, controls.bottom, p + Vec2::new(i, j)) * (wx * wy);
        }
    }
    value
}

fn allocated<T>(len: usize) -> Result<Vec<T>, EffectFloatFrameError> {
    let mut items = Vec::new();
    items
        .try_reserve_exact(len)
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable {
            required_bytes: len.saturating_mul(std::mem::size_of::<T>()),
        })?;
    Ok(items)
}

/// Clamped box of radius r plus a fractional weight on the next tap.
/// Sum fits in 32 bits even at 65535 * 103 * 256.
pub(super) fn filter_line(
    src: &[u32],
    dst: &mut [u32],
    base: usize,
    stride: usize,
    n: usize,
    r: i32,
    f: u32,
) {
    let at = |i: i32| src[base + (i.clamp(0, n as i32 - 1) as usize) * stride];
    let mut sum = (-r..=r).map(at).sum::<u32>();
    let total = (2 * r as u32 + 1) * 256 + 2 * f;
    for j in 0..n as i32 {
        let right = at(j + r + 1);
        let weighted = sum * 256 + (at(j - r - 1) + right) * f;
        dst[base + j as usize * stride] = (weighted + total / 2) / total;
        sum = sum - at(j - r) + right;
    }
}

fn norm(v: Vec3) -> Vec3 {
    let m = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    v * (1. / m)
}

fn dot(u: Vec3, v: Vec3) -> f32 {
    (u.x * v.x + u.y * v.y + u.z * v.z).clamp(0., 1.)
}

fn normal(c: &Controls, heights: &[u32], x: usize, y: usize) -> Vec3 {
    if heights.is_empty() {
        return Vec3::Z;
    }
    let w = c.grid[2] as usize;
    let h = c.grid[3] as usize;
    let at = |i: usize, j: usize| heights[j * w + i] as f32;
    let dx = at(x.saturating_sub(1), y) - at((x + 1).min(w - 1), y);
    let dy = at(x, y.saturating_sub(1)) - at(x, (y + 1).min(h - 1));
    norm(Vec3::new(dx * c.slope[0], dy * c.slope[1], 1.))
}

struct Incident {
    normal: Vec3,
    light: Vec3,
    attenuation: f32,
}

fn illuminate(c: &Controls, pos: Vec2, n: Vec3) -> Incident {
    if c.world[0][3] == 0. {
        let [x, y, z, point] = c.light;
        let offset = (pos + Vec2::splat(0.5)) * Vec2::new(c.grid[0], c.grid[1]) * point;
        return Incident {
            normal: n,
            light: norm(Vec3::new(x - offset.x, y - offset.y, z)),
            attenuation: 1.,
        };
    }
    let [x, y] = (pos + Vec2::splat(0.5)).to_array();
    let [u, v] = c.world.map(|[a, b, t, _]| a * x + b * y + t);
    let (to_light, falloff) = crate::scene_lighting::scene_incident(&c.incident, [u, v, 0.]);
    // Only rays arriving from above enter the water. A dark sample
    // retains a finite direction so the half-vector remains defined.
    if to_light[2] <= 0. {
        return Incident { normal: n, light: Vec3::Z, attenuation: 0. };
    }
    let [a, b, d, e] = c.gradient;
    let normal = norm(Vec3::new(a * n.x + b * n.y, d * n.x + e * n.y, n.z));
    Incident {
        normal,
        light: Vec3::from_array(to_light),
        attenuation: falloff,
    }
}

fn photon_mass(c: &Controls, attenuation: f32) -> f32 {
    (c.sampling[3] * attenuation + 0.5).floor()
}

// Snell's law with a downward incident ray -light. The result is
// horizontal travel per unit of vertical descent through the water.
fn refracted(n: Vec3, light: Vec3, eta: f32) -> Vec2 {
    if eta == 1. {
        return -light.truncate() * (1. / light.z);
    }
    let ci = dot(n, light);
    let cosine = (1. - (eta * eta) * (1. - ci * ci)).max(0.).sqrt();
    let travel = light * eta + n * (cosine - eta * ci).max(0.);
    -travel.truncate() * (1. / travel.z)
}

fn focus(c: &Controls, beam: Incident, p: Vec2) -> Vec2 {
    let flat = refracted(Vec3::Z, beam.light, c.optics[0]);
    let shifted = refracted(beam.normal, beam.light, c.optics[0]);
    let delta = shifted - flat;
    // Transpose the gradient map to bring the physical ray back into
    // the current raster. The existing depth factors convert its units.
    let [a, b, d, e] = c.gradient;
    let delta = if c.world[0][3] == 0. {
        delta
    } else {
        Vec2::new(a * delta.x + d * delta.y, b * delta.x + e * delta.y)
    };
    p + delta * Vec2::new(c.slope[2], c.slope[3])
}

/// Split one quantum into four nonnegative weights. Deriving the other
/// three by subtraction conserves both marginals and the exact total.
pub(super) fn weights(x: u32, y: u32, q: u32) -> [u32; 4] {
    let a = ((q - x) * (q - y) + q / 2) / q;
    let b = q - y - a;
    [a, b, q - x - a, x - b]
}

fn deposit(c: &Controls, energy: &mut [u32], pos: Vec2, q: f32) {
    let bounds = Vec2::new(c.grid[2] - 1., c.grid[3] - 1.);
    let p = pos.clamp(Vec2::ZERO, bounds);
    let [x, y] = p.as_uvec2().to_array();
    let [fx, fy] = ((p - p.floor()) * q + Vec2::splat(0.5)).floor().as_uvec2().to_array();
    let i = (y * c.grid[2] as u32 + x) as usize;
    let stride = c.grid[2] as usize;
    for (delta, amount) in [0, 1, stride, stride + 1].into_iter().zip(weights(fx, fy, q as u32)) {
        if amount != 0 {
            energy[i + delta] += amount;
        }
    }
}

fn highlight(cosine: f32, exponent: f32) -> f32 {
    let mut n = exponent as u32;
    let mut factor = cosine;
    let mut power = 1.;
    while n != 0 {
        if n & 1 != 0 {
            power *= factor;
        }
        factor *= factor;
        n >>= 1;
    }
    power * (1. + exponent.fract() * (cosine - 1.))
}

struct Scene<'a> {
    bottom: EffectFloatFrameView<'a>,
    sky: Option<EffectFloatFrameView<'a>>,
    controls: Controls,
}

impl Scene<'_> {
    fn shade(&self, p: Vec2, n: Vec3, energy: f32) -> [f32; 4] {
        let c = &self.controls;
        let [eta, strength, sx, sy] = c.optics;
        let offset = refracted(n, Vec3::Z, eta) * Vec2::new(c.slope[2], c.slope[3]);
        let floor = bottom(self.bottom, c, p + offset);
        let reflection = if let Some(sky) = self.sky {
            let uv = p + n.truncate() * (2. * n.z) * Vec2::new(sx, sy);
            sample(sky, c.sky, uv)
        } else {
            Vec4::ZERO
        };
        let reflect = c.sampling[2];
        let a = floor.w.clamp(0., 1.);
        let coverage = a + (1. - a) * (reflection.w * reflect).clamp(0., 1.);
        if coverage <= 0. {
            return [0.; 4];
        }
        let [ambient, diffuse, specular, sharpness] = c.material;
        let Incident { normal: n, light: l, attenuation } = illuminate(c, p, n);
        let incidence = dot(n, l);
        let half = norm(l + Vec3::Z);
        let spec = if incidence > 0. {
            specular * highlight(dot(n, half), sharpness) * attenuation
        } else {
            0.
        };
        // Apply only the difference from the quantized incident flux. Flat
        // water must retain the original, continuous spotlight feather.
        let baseline = photon_mass(c, attenuation) / c.sampling[3];
        let concentration = (attenuation + strength * (energy - baseline)).max(0.);
        let direct = diffuse * incidence * concentration;
        let tint = Vec4::from_array(c.paint);
        let lamp = Vec4::from_array(c.lamp);
        let color = floor.truncate() * (1. - tint.w) + tint.truncate() * (a * tint.w);
        let emission = lamp.truncate() * lamp.w;
        let ambient = Vec4::from_array(c.environment).truncate() * ambient;
        let lit = color * ambient + (color * direct + Vec3::splat(a * spec)) * emission;
        let premult = lit + reflection.truncate() * reflect;
        let [r, g, b] = premult.to_array().map(|channel| channel / coverage);
        [r, g, b, coverage]
    }
}

pub(super) fn render<E: From<Error> + From<EffectFloatFrameError>>(
    primary: EffectFloatFrameView<'_>,
    sources: &[Option<AuxiliaryFloatFrame<'_>>],
    grade: &CausticsGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let roles: [Option<AuxiliaryFloatFrame<'_>>; 3] =
        sources.try_into().map_err(|_| Error::Sources)?;
    let [base, water, sky] = roles;
    let extent = primary.extent();
    let count = raster_len(extent)?;
    let (w, h) = (extent.width() as usize, extent.height() as usize);
    let controls = grade.controls(
        extent,
        primary.sampling(),
        roles.map(|slot| {
            slot.map(|r| CausticsRaster {
                extent: r.frame.extent(),
                sampling: r.frame.sampling(),
                transform: r.transform,
            })
        }),
    )?;
    let scene = Scene {
        bottom: base.map_or(primary, |r| r.frame),
        sky: sky.filter(|_| controls.sampling[2] > 0.).map(|r| r.frame),
        controls,
    };
    let projects = grade.projects_light(water.is_some());
    checkpoint()?;
    let mut heights = Vec::new();
    let mut scratch = Vec::new();
    if let Some(surface) = water.filter(|_| grade.has_surface(true)) {
        heights = allocated(count)?;
        scratch = allocated(count)?;
        for y in 0..h {
            checkpoint()?;
            for x in 0..w {
                let v = sample(surface.frame, controls.water, Vec2::new(x as f32, y as f32));
                let [r, g, b, _] = controls.luminance;
                let luma = (r * v.x + g * v.y + b * v.z).clamp(0., 1.);
                heights.push((luma * 65535. + 0.5).floor() as u32);
            }
            scratch.resize(heights.len(), 0);
        }
        let r = controls.filter[0] as i32;
        let f = controls.filter[1] as u32;
        for y in 0..h {
            checkpoint()?;
            filter_line(&heights, &mut scratch, y * w, 1, w, r, f);
        }
        for x in 0..w {
            checkpoint()?;
            filter_line(&scratch, &mut heights, x, w, h, r, f);
        }
        if projects {
            for chunk in scratch.chunks_mut(4096) {
                checkpoint()?;
                chunk.fill(0);
            }
            for y in 0..h {
                checkpoint()?;
                for x in 0..w {
                    let n = normal(&controls, &heights, x, y);
                    let p = Vec2::new(x as f32, y as f32);
                    let beam = illuminate(&controls, p, n);
                    let q = photon_mass(&controls, beam.attenuation);
                    if q > 0. {
                        deposit(&controls, &mut scratch, focus(&controls, beam, p), q);
                    }
                }
            }
        }
    }
    let mut output = allocated(count)?;
    for y in 0..h {
        for x in 0..w {
            if x % 1024 == 0 {
                checkpoint()?;
            }
            let n = normal(&controls, &heights, x, y);
            let energy = if projects {
                scratch[y * w + x] as f32 / controls.sampling[3]
            } else {
                1.
            };
            output.push(scene.shade(Vec2::new(x as f32, y as f32), n, energy));
        }
    }
    checkpoint()?;
    Ok(output)
}
