//! Immutable simulated surface. Device and CPU evaluate the same continuous
//! field at the output pixel centres; an optional ground is a live visual port.
pub(crate) mod history;
pub(crate) mod solve;
use crate::{
    auxiliary::sample_auxiliary_associated_f32, AuxiliaryFloatFrame, AuxiliarySampling,
    EffectFloatFrameError, EffectFloatFrameView,
};
use std::hash::{Hash, Hasher};

#[derive(Debug, thiserror::Error)]
pub(crate) enum WaveError {
    #[error("wave replay exceeds the cold simulation budget")]
    Budget,
    #[error("wave integration overflow")]
    Unstable,
    #[error("invalid wave world control: {0}")]
    Parameter(&'static str),
    #[error(transparent)]
    Time(#[from] mondrian_core::TimelineTimeError),
    #[error(transparent)]
    Query(#[from] mondrian_core::automation::AutomationQueryError),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("wave world requires a valid optional ground layer")]
pub struct WaveWorldError;

#[derive(Clone, PartialEq)]
pub struct WaveWorldGrade {
    heights: Vec<f32>,
    controls: [[f32; 4]; 4],
    pub(crate) history: history::TerrainHistory,
}

impl std::fmt::Debug for WaveWorldGrade {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WaveWorldGrade")
            .field("controls", &self.controls)
            .finish_non_exhaustive()
    }
}

impl Hash for WaveWorldGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.history.hash(state);
        self.heights.len().hash(state);
        for &v in self.controls.iter().flatten().chain(&self.heights) {
            (if v == 0. { 0 } else { v.to_bits() }).hash(state);
        }
    }
}

impl WaveWorldGrade {
    pub(crate) fn new(heights: Vec<f32>, controls: [[f32; 4]; 4]) -> Self {
        Self {
            heights,
            controls,
            history: history::TerrainHistory::Procedural,
        }
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            + self.heights.capacity() * size_of::<f32>()
            + self.history.retained_bytes()
    }

    pub fn heights(&self) -> &[f32] {
        &self.heights
    }

    pub fn gpu_controls(&self, ground: Option<[f32; 6]>) -> Result<[[f32; 4]; 6], WaveWorldError> {
        let [a, b, c, d, e, f] = ground.unwrap_or(crate::IDENTITY_AFFINE);
        if ![a, b, c, d, e, f].into_iter().all(f32::is_finite) {
            return Err(WaveWorldError);
        }
        let [tone, light, terrain, luma] = self.controls;
        Ok([
            tone,
            light,
            terrain,
            luma,
            [a, b, c, f32::from(ground.is_some())],
            [d, e, f, 1.],
        ])
    }

    fn sample(&self, p: [f32; 2]) -> f32 {
        let n = self.controls[0][0] as usize;
        let [x, y] = p.map(|v| v.clamp(0., (n - 1) as f32));
        let [i, j] = [x as usize, y as usize];
        let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
        let row = |r: usize| {
            mix(
                self.heights[r * n + i],
                self.heights[r * n + (i + 1).min(n - 1)],
                x.fract(),
            )
        };
        mix(row(j), row((j + 1).min(n - 1)), y.fract())
    }

    fn shade(&self, source: [f32; 4], uv: [f32; 2], ground: f32) -> [f32; 4] {
        let [[n, b, c, exponent], [lx, ly, lz, scale], [steep, height, wave, transparency], _] =
            self.controls;
        let [x, y] = uv.map(|v| v * n - 0.5);
        let h = self.sample([x, y]);
        let value = if scale < 0. {
            h
        } else {
            let dx = self.sample([x - 1., y]) - self.sample([x + 1., y]);
            let dy = self.sample([x, y - 1.]) - self.sample([x, y + 1.]);
            let strength = scale * n * 0.5;
            let u = dx * strength;
            let v = dy * strength;
            (u * lx + v * ly + lz) / (1. + u * u + v * v).sqrt() - lz
        };
        let relief = ground * (ground - height) * steep;
        let level = b + c * (value * (1. - ground * wave) + relief);
        let gray = level.clamp(0., 1.).powf(exponent);
        let a = source[3].clamp(0., 1.) * transparency;
        let opacity = 1. - transparency;
        if opacity == 0. {
            return source;
        }
        let alpha = opacity + a;
        let mut out = [alpha; 4];
        for k in 0..3 {
            out[k] = (gray * opacity + source[k] * a) / alpha;
        }
        out
    }
}

pub(crate) fn apply_controlled<E: From<WaveWorldError> + From<EffectFloatFrameError>>(
    primary: EffectFloatFrameView<'_>,
    sources: &[Option<AuxiliaryFloatFrame<'_>>],
    grade: &WaveWorldGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let [ground] = sources else {
        return Err(WaveWorldError.into());
    };
    if ground.is_some_and(|l| {
        l.frame.extent().is_empty() || !l.frame.format().alpha().is_straight_compatible()
    }) {
        return Err(WaveWorldError.into());
    }
    grade.gpu_controls(ground.map(|g| g.transform))?;
    checkpoint()?;
    let mut out = Vec::new();
    out.try_reserve_exact(primary.pixels().len()).map_err(|_| {
        EffectFloatFrameError::AllocationUnavailable {
            required_bytes: size_of_val(primary.pixels()),
        }
    })?;
    let (w, h) = (primary.extent().width(), primary.extent().height());
    for (i, &source) in primary.pixels().iter().enumerate() {
        if i.is_multiple_of(1024) {
            checkpoint()?;
        }
        let uv = [
            ((i % w as usize) as f32 + 0.5) / w as f32,
            ((i / w as usize) as f32 + 0.5) / h as f32,
        ];
        let g = ground.map_or(0., |frame| {
            let sample = sample_auxiliary_associated_f32(
                frame,
                uv,
                AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
            );
            let [r, g, b, _] = grade.controls[3];
            (r * sample[0] + g * sample[1] + b * sample[2]).clamp(0., 1.)
        });
        out.push(grade.shade(source, uv, g));
    }
    Ok(out)
}
