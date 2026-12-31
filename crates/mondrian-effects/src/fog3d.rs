//! Scene-linear depth fog with explicit far-background samples.
use crate::{
    adjustment::EffectRasterRegion,
    auxiliary::sample_auxiliary_associated_f32,
    data_plane::{depth_range, NativeGrid},
    AuxiliaryFloatFrame, AuxiliarySampling, EffectFloatFrameError, EffectFloatFrameView,
};
use std::hash::{Hash, Hasher};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fog3DParameters {
    pub color: [f32; 4],
    pub start_depth: f32,
    pub end_depth: f32,
    pub opacity: f32,
    pub scattering: f32,
    pub fog_background: f32,
    pub layer_contribution: f32,
}

impl Default for Fog3DParameters {
    fn default() -> Self {
        Self {
            color: [1.; 4],
            start_depth: 0.,
            end_depth: 0.,
            opacity: 100.,
            scattering: 50.,
            fog_background: 1.,
            layer_contribution: 0.,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Fog3DError {
    #[error("fog needs finite color and depth values, unit background and alpha, and percentages in 0..=100")]
    Parameters,
    #[error("fog needs an untransformed native depth plane and one optional gradient layer")]
    Sources,
    #[error(transparent)]
    Frame(#[from] EffectFloatFrameError),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fog3DGrade {
    color: [f32; 4],
    range: [f32; 4],
    contribution: f32,
}

impl Hash for Fog3DGrade {
    fn hash<H: Hasher>(&self, h: &mut H) {
        for x in self.color.into_iter().chain(self.range).chain([self.contribution]) {
            (if x == 0. { 0 } else { x.to_bits() }).hash(h);
        }
    }
}

impl Fog3DGrade {
    pub fn new(params: Fog3DParameters) -> Result<Self, Fog3DError> {
        let p = params;
        if !p.start_depth.is_finite()
            || !p.end_depth.is_finite()
            || !p.color.into_iter().all(f32::is_finite)
            || !(0.0..=1.).contains(&p.color[3])
            || !(0.0..=1.).contains(&p.fog_background)
            || ![p.opacity, p.scattering, p.layer_contribution]
                .into_iter()
                .all(|v| (0.0..=100.).contains(&v))
        {
            return Err(Fog3DError::Parameters);
        }
        let mut color = p.color;
        color[3] *= p.opacity / 100.;
        let canonical = |v: f32| if v == 0. { 0. } else { v };
        Ok(Self {
            color,
            range: [
                canonical(p.start_depth),
                canonical(p.end_depth),
                p.scattering / 50. - 1.,
                p.fog_background,
            ],
            contribution: p.layer_contribution / 100.,
        })
    }

    pub fn gpu_controls(self, gradient: Option<[f32; 6]>) -> Result<[[f32; 4]; 4], Fog3DError> {
        let matrix = gradient.unwrap_or(crate::IDENTITY_AFFINE);
        if !matrix.into_iter().all(f32::is_finite) {
            return Err(Fog3DError::Sources);
        }
        let [a, b, c, d, e, f] = matrix;
        Ok([
            self.color,
            self.range,
            [a, b, c, self.contribution],
            [d, e, f, f32::from(gradient.is_some())],
        ])
    }

    fn factor(self, [z, inf, reserved, valid]: [f32; 4]) -> Option<f32> {
        if valid != 1. || reserved != 0. || !z.is_finite() || z < 0. {
            return None;
        }
        let [start, end, curve, _] = self.range;
        let t = if inf == 1. && z == 0. {
            f32::from(end >= start)
        } else if inf != 0. {
            return None;
        } else if start == end {
            f32::from(z > start)
        } else {
            depth_range::ratio(z, start, end, true).clamp(0., 1.)
        };
        Some((t + (curve * t) * (1. - t)).clamp(0., 1.))
    }

    fn shade(
        self,
        mut pixel: [f32; 4],
        depth: [f32; 4],
        gradient: impl FnOnce() -> [f32; 4],
    ) -> [f32; 4] {
        let Some(factor) = self.factor(depth) else {
            return pixel;
        };
        let alpha = pixel[3].clamp(0., 1.);
        let background = (1. - alpha) * self.range[3] * self.color[3];
        let fog = alpha * factor * self.color[3] + background;
        let output_alpha = (alpha + background).min(1.);
        if fog <= 0. || output_alpha <= 0. {
            return pixel;
        }
        let amount = (fog / output_alpha).min(1.);
        let layer = if self.contribution > 0. {
            gradient()
        } else {
            [0.; 4]
        };
        let base = 1. - layer[3].clamp(0., 1.) * self.contribution;
        for i in 0..3 {
            let color =
                (self.color[i] * base + layer[i] * self.contribution).clamp(f32::MIN, f32::MAX);
            pixel[i] = (pixel[i] * (1. - amount) + color * amount).clamp(f32::MIN, f32::MAX);
        }
        pixel[3] = output_alpha;
        pixel
    }
}

/// Return a new full-resolution frame. Neither input is consumed.
pub fn fog3d_frame_f32(
    primary: EffectFloatFrameView<'_>,
    depth: AuxiliaryFloatFrame<'_>,
    gradient: Option<AuxiliaryFloatFrame<'_>>,
    grade: Fog3DGrade,
) -> Result<Vec<[f32; 4]>, Fog3DError> {
    primary.validate()?;
    depth.frame.validate()?;
    if let Some(layer) = gradient {
        layer.frame.validate()?;
    }
    apply_controlled(primary, &[Some(depth), gradient], grade, &mut || Ok(()))
}

pub(crate) fn apply_controlled<E: From<Fog3DError> + From<EffectFloatFrameError>>(
    primary: EffectFloatFrameView<'_>,
    sources: &[Option<AuxiliaryFloatFrame<'_>>],
    grade: Fog3DGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let [Some(depth), layer] = sources else {
        return Err(Fog3DError::Sources.into());
    };
    let extent = primary.extent();
    let (w, h) = (extent.width(), extent.height());
    let len = primary.pixels().len();
    let grid = NativeGrid::new(len, EffectRasterRegion::full_frame(w, h), *depth)
        .ok_or(Fog3DError::Sources)?;
    if layer.is_some_and(|l| {
        l.frame.extent().is_empty() || !l.frame.format().alpha().is_straight_compatible()
    }) || !depth.frame.format().alpha().is_straight_compatible()
    {
        return Err(Fog3DError::Sources.into());
    }
    grade.gpu_controls(layer.map(|frame| frame.transform))?;
    checkpoint()?;
    let mut out = Vec::new();
    out.try_reserve_exact(len)
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable {
            required_bytes: std::mem::size_of_val(primary.pixels()),
        })?;
    for (y, row) in primary.pixels().chunks_exact(w as usize).enumerate() {
        let v = (y as f32 + 0.5) / h as f32;
        for (x, &pixel) in row.iter().enumerate() {
            if x.is_multiple_of(1024) {
                checkpoint()?;
            }
            let d = grid.sample(x as u32, y as u32);
            out.push(grade.shade(pixel, d, || {
                layer.map_or([0.; 4], |frame| {
                    sample_auxiliary_associated_f32(
                        frame,
                        [(x as f32 + 0.5) / w as f32, v],
                        AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
                    )
                })
            }));
        }
    }
    Ok(out)
}
