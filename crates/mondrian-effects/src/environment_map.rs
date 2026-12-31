//! Infinite environment as seen from the active composition camera.
//! The environment owns its complete angular chart. No planar crop or
//! primary-grid scaling is applied to the source texels.
use crate::{
    materialize_finite_coverage_controlled,
    vr_sampling::{SphereLayout, SphereSampler},
    AuxiliaryFloatFrame, AuxiliarySampling, EffectAlphaConsumer, EffectColorDomain,
    EffectFloatExecutionError, EffectFloatFrame, EffectFloatFrameError, EffectFloatFrameView,
    EffectFrameExtent, EffectProcessorControl, EffectRasterBounds, EffectValueFormat,
    EffectWorkingPrecision,
};
use mondrian_core::{ColorFrameAlpha, ImageSampling};
use std::hash::{Hash, Hasher};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EnvironmentMapping {
    Equirectangular,
    AngularProbe,
    VerticalCross,
}
impl EnvironmentMapping {
    fn layout(self) -> SphereLayout {
        match self {
            Self::Equirectangular => SphereLayout::Equirectangular,
            Self::AngularProbe => SphereLayout::Fisheye,
            Self::VerticalCross => SphereLayout::VerticalCross,
        }
    }
}

/// Frozen directional camera. Camera translation has no parallax at infinity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnvironmentCamera {
    rows: [[f32; 3]; 3],
    tangent: f32,
}
impl EnvironmentCamera {
    pub fn from_world_from_camera(rows: [[f64; 3]; 3], horizontal_fov: f64) -> Option<Self> {
        let r = glam::DMat3::from_cols_array_2d(&rows);
        if !(0.01..=179.99).contains(&horizontal_fov)
            || !r.is_finite()
            || !(r.transpose() * r).abs_diff_eq(glam::DMat3::IDENTITY, 1e-6)
            || r.determinant() <= 0.
        {
            return None;
        }
        Some(Self {
            rows: rows.map(|row| row.map(|v| v as f32)),
            tangent: (horizontal_fov * 0.5).to_radians().tan() as f32,
        })
    }
}
impl Default for EnvironmentCamera {
    fn default() -> Self {
        Self {
            rows: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            tangent: 1.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnvironmentMapGrade {
    mapping: EnvironmentMapping,
    pan: f32,
    filtered: bool,
    distortion: f32,
    camera: EnvironmentCamera,
}
impl EnvironmentMapGrade {
    pub fn new(
        mapping: EnvironmentMapping,
        pan: f32,
        filtered: bool,
        distortion: f32,
    ) -> Option<Self> {
        if !(-10000.0..=10000.).contains(&pan) || !(-200.0..=500.).contains(&distortion) {
            return None;
        }
        Some(Self {
            mapping,
            pan: pan.rem_euclid(360.),
            filtered: filtered || mapping != EnvironmentMapping::Equirectangular,
            distortion,
            camera: EnvironmentCamera::default(),
        })
    }
    pub fn with_camera(self, camera: EnvironmentCamera) -> Self {
        Self { camera, ..self }
    }
    pub fn accepts_map(&self, size: [u32; 2]) -> bool {
        self.mapping.layout().accepts(size)
    }
    pub(crate) fn hash_state(&self, state: &mut impl Hasher) {
        self.mapping.hash(state);
        self.filtered.hash(state);
        for v in [self.pan, self.distortion, self.camera.tangent]
            .into_iter()
            .chain(self.camera.rows.into_iter().flatten())
        {
            (if v == 0. { 0 } else { v.to_bits() }).hash(state);
        }
    }
    /// Three camera rows, pixel-center grid, and chart policy. Input uses
    /// image Y down. The sphere sampler and atlas use Y up.
    pub fn gpu_controls(
        self,
        stage: EffectRasterBounds,
        sampling: ImageSampling,
        external: bool,
    ) -> [[f32; 4]; 5] {
        let size = stage.extent();
        let [sx, sy] = sampling.render_scale().map(|s| s.to_f64());
        let w = f64::from(size.width().max(1));
        let dy = (2. * sx / (w * sy * sampling.sample_aspect_ratio().to_f64())) as f32;
        let [right, down, front] = self.camera.rows;
        let (sin, cos) = match self.pan {
            0. | 360. => (0., 1.),
            90. => (1., 0.),
            180. => (0., -1.),
            270. => (-1., 0.),
            _ => self.pan.to_radians().sin_cos(),
        };
        let row = |a: f32, b: f32| {
            let [x, y, z]: [f32; 3] = std::array::from_fn(|i| a * right[i] + b * front[i]);
            [x, y, z, 0.]
        };
        [
            row(cos, sin),
            [-down[0], -down[1], -down[2], 0.],
            row(-sin, cos),
            [
                size.width() as f32 * 0.5,
                size.height() as f32 * 0.5,
                (2. / w) as f32,
                dy,
            ],
            [
                self.camera.tangent,
                self.distortion * 0.01,
                self.mapping.layout() as i32 as f32,
                (u8::from(self.filtered) | u8::from(external) << 1) as f32,
            ],
        ]
    }
}

fn ray(c: &[[f32; 4]; 5], x: f32, y: f32) -> [f32; 3] {
    let [cx, cy, dx, dy] = c[3];
    let (u, v) = ((x - cx) * dx, (y - cy) * dy);
    let [tan, d, ..] = c[4];
    let r = u * u + v * v;
    let k = if d == 0. {
        tan
    } else {
        let warp = d * (r / (1. + r));
        if d > 0. {
            tan * (1. + warp)
        } else {
            tan / (1. - 0.5 * warp)
        }
    };
    let (x, y) = (u * k, v * k);
    [0, 1, 2].map(|i| (c[i][0] * x + c[i][1] * y) + c[i][2])
}

pub(crate) fn render_environment<E: From<EffectFloatFrameError>>(
    input: EffectFloatFrameView<'_>,
    bounds: EffectRasterBounds,
    map: Option<(AuxiliaryFloatFrame<'_>, AuxiliarySampling)>,
    grade: EnvironmentMapGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let stage = input.extent();
    if stage.is_empty() {
        return Ok(Vec::new());
    }
    let external = map.is_some();
    let frame = map.map_or(input, |(map, _)| map.frame);
    let size = frame.extent();
    let sampler = SphereSampler::new(
        frame.pixels(),
        [size.width(), size.height()],
        grade.mapping.layout(),
    )
    .ok_or(EffectFloatFrameError::EnvironmentLayoutMismatch { actual: size })?;
    let c = grade.gpu_controls(bounds, input.sampling(), external);
    let width = stage.width() as usize;
    let mut out = Vec::new();
    out.try_reserve_exact(input.pixels().len()).map_err(|_| {
        EffectFloatFrameError::AllocationUnavailable {
            required_bytes: std::mem::size_of_val(input.pixels()),
        }
    })?;
    for (y, row) in input.pixels().chunks_exact(width).enumerate() {
        for (x, pixel) in row.iter().enumerate() {
            if x.is_multiple_of(128) {
                checkpoint()?;
            }
            let alpha = if external { pixel[3].clamp(0., 1.) } else { 1. };
            if alpha == 0. {
                out.push([0.; 4]);
                continue;
            }
            let [r, g, b, a] =
                sampler.sample(ray(&c, x as f32 + 0.5, y as f32 + 0.5), grade.filtered);
            let coverage = a.clamp(0., 1.) * alpha;
            out.push(if coverage > 0. {
                [r, g, b, coverage]
            } else {
                [0.; 4]
            });
        }
    }
    Ok(out)
}

fn straight_format() -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    )
}

/// Project a straight scene-linear frame with an optional environment.
pub fn environment_map_frame_f32(
    input: EffectFloatFrameView<'_>,
    environment: Option<AuxiliaryFloatFrame<'_>>,
    grade: EnvironmentMapGrade,
) -> Result<EffectFloatFrame, EffectFloatFrameError> {
    let expected = straight_format();
    if input.format() != expected {
        return Err(EffectFloatFrameError::FormatMismatch { expected, actual: input.format() });
    }
    input.validate()?;
    let extent = input.extent();
    let environment = {
        if let Some(environment) = environment {
            if environment.frame.format() != expected {
                return Err(EffectFloatFrameError::FormatMismatch {
                    expected,
                    actual: environment.frame.format(),
                });
            }
            environment.frame.validate()?;
        }
        environment.map(|frame| (frame, AuxiliarySampling::PRIMARY_GRID_LINEAR_CLAMP))
    };
    let pixels = render_environment(
        input,
        EffectRasterBounds::from_extent(extent),
        environment,
        grade,
        &mut || Ok::<_, EffectFloatFrameError>(()),
    )?;
    EffectFloatFrame::from_pixels(extent, input.format(), input.sampling(), pixels)
}

pub(crate) fn apply_environment_map_controlled(
    input: EffectFloatFrame,
    source: EffectFrameExtent,
    environment: Option<(AuxiliaryFloatFrame<'_>, AuxiliarySampling)>,
    grade: EnvironmentMapGrade,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
    if input.is_empty() {
        return Ok(input);
    }
    let mut checkpoint = || {
        control
            .checkpoint()
            .map_err(|reason| EffectFloatExecutionError::Stopped { reason })
    };
    let mut input = materialize_finite_coverage_controlled(
        input,
        EffectAlphaConsumer::StraightCoverageOperation,
        &mut checkpoint,
    )?;
    let bounds = EffectRasterBounds::centered_on(source, input.extent())
        .ok_or(EffectFloatFrameError::ExtentOverflow)?;
    *input.allocation_mut() =
        render_environment(input.view(), bounds, environment, grade, &mut checkpoint)?;
    input.set_format_after_write(input.format().with_alpha(ColorFrameAlpha::StraightCoverage));
    input.view().validate_controlled(&mut checkpoint)?;
    Ok(input)
}

#[cfg(test)]
mod tests;
