//! Orthographic projection of a textured sphere or open cylinder.
//! All author-grid geometry and material constants are resolved once per frame.

use crate::{
    materialize_finite_coverage_controlled, AuxiliaryFloatFrame, AuxiliarySampling,
    EffectAlphaConsumer, EffectColorDomain, EffectFloatExecutionError, EffectFloatFrame,
    EffectFloatFrameError, EffectFloatFrameView, EffectFrameExtent, EffectProcessorControl,
    EffectRasterBounds, EffectValueFormat, EffectWorkingPrecision,
};
use glam::{Mat3, Vec2, Vec3, Vec4};
use mondrian_core::{ColorFrameAlpha, ImageSampling};
use std::f32::consts::PI;
use std::hash::{Hash, Hasher};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SurfaceShape {
    Sphere,
    Cylinder,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SurfaceSide {
    Both,
    Outside,
    Inside,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RotationOrder {
    Xyz,
    Xzy,
    Yxz,
    Yzx,
    Zxy,
    Zyx,
}

/// Angles in degrees. Offset and radius use the authoring grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceParameters {
    pub shape: SurfaceShape,
    pub rotation: [f32; 3],
    pub order: RotationOrder,
    pub radius: f32,
    pub offset: [f32; 2],
    pub side: SurfaceSide,
    pub light_intensity: f32,
    pub light_color: [f32; 4],
    pub light_height: f32,
    pub light_direction: f32,
    pub ambient: f32,
    pub diffuse: f32,
    pub specular: f32,
    pub roughness: f32,
    pub metal: f32,
    pub reflective: f32,
    pub internal_shadows: bool,
    pub transparency_falloff: bool,
}
impl Default for SurfaceParameters {
    fn default() -> Self {
        Self {
            shape: SurfaceShape::Sphere,
            rotation: [0.; 3],
            order: RotationOrder::Xyz,
            radius: 200.,
            offset: [128.; 2],
            side: SurfaceSide::Both,
            light_intensity: 100.,
            light_color: [1.; 4],
            light_height: 40.,
            light_direction: -85.,
            ambient: 10.,
            diffuse: 100.,
            specular: 10.,
            roughness: 0.04999,
            metal: 100.,
            reflective: 0.,
            internal_shadows: false,
            transparency_falloff: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SurfaceMapError {
    #[error("invalid surface map parameter {0}")]
    InvalidParameter(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceMapGrade(SurfaceParameters);
impl SurfaceMapGrade {
    pub fn new(p: SurfaceParameters) -> Result<Self, SurfaceMapError> {
        for (name, x, max) in [
            ("radius", p.radius, 10000.),
            ("light_intensity", p.light_intensity, 1000.),
            ("ambient", p.ambient, 200.),
            ("diffuse", p.diffuse, 100.),
            ("specular", p.specular, 100.),
            ("metal", p.metal, 100.),
            ("reflective", p.reflective, 100.),
            ("light_height", p.light_height.abs(), 100.),
        ] {
            if !(0.0..=max).contains(&x) {
                return Err(SurfaceMapError::InvalidParameter(name));
            }
        }
        if !(0.0009918..=0.5).contains(&p.roughness) {
            return Err(SurfaceMapError::InvalidParameter("roughness"));
        }
        for (name, values) in [
            ("rotation", p.rotation.as_slice()),
            ("offset", p.offset.as_slice()),
            ("light_color", p.light_color.as_slice()),
            ("light_direction", std::slice::from_ref(&p.light_direction)),
        ] {
            if values.iter().any(|v| !v.is_finite()) {
                return Err(SurfaceMapError::InvalidParameter(name));
            }
        }
        Ok(Self(p))
    }

    pub(crate) fn hash_state(&self, state: &mut impl Hasher) {
        let p = self.0;
        p.shape.hash(state);
        p.order.hash(state);
        p.side.hash(state);
        for v in p.rotation.into_iter().chain(p.offset).chain(p.light_color).chain([
            p.radius,
            p.light_intensity,
            p.light_height,
            p.light_direction,
            p.ambient,
            p.diffuse,
            p.specular,
            p.roughness,
            p.metal,
            p.reflective,
        ]) {
            (if v == 0.0 { 0 } else { v.to_bits() }).hash(state);
        }
        p.internal_shadows.hash(state);
        p.transparency_falloff.hash(state);
    }

    /// Shared CPU and shader representation. Local basis columns express screen
    /// right, up and observer directions in object coordinates.
    pub fn gpu_controls(
        self,
        stage: EffectRasterBounds,
        sampling: ImageSampling,
        environment: Option<([f32; 6], AuxiliarySampling)>,
    ) -> [[f32; 4]; 10] {
        let p = self.0;
        let [x, y, z] = p.rotation.map(|angle| (angle % 360.0).to_radians());
        let (x, y, z) = (
            Mat3::from_rotation_x(x),
            Mat3::from_rotation_y(y),
            Mat3::from_rotation_z(z),
        );
        let inverse = match p.order {
            RotationOrder::Xyz => z * y * x,
            RotationOrder::Xzy => y * z * x,
            RotationOrder::Yxz => z * x * y,
            RotationOrder::Yzx => x * z * y,
            RotationOrder::Zxy => y * x * z,
            RotationOrder::Zyx => x * y * z,
        }
        .transpose();
        let aspect = sampling.sample_aspect_ratio().to_f64() as f32;
        let [sx, sy] = sampling.render_scale().map(|v| v.to_f64() as f32);
        let [dx, dy] = [aspect / sx, sy.recip()];
        let [ox, oy] = stage.origin_half_pixels().map(|v| v as f32 * 0.5);
        let half_height = match p.shape {
            SurfaceShape::Sphere => 0.0,
            SurfaceShape::Cylinder => {
                PI * (stage.extent().height() as f32 * dy)
                    / (stage.extent().width().max(1) as f32 * dx)
            }
        };
        let (sin, cos) = (p.light_direction % 360.).to_radians().sin_cos();
        let height = p.light_height * 0.01;
        let planar = (1. - height * height).max(0.).sqrt();
        let light = inverse * Vec3::new(cos * planar, -sin * planar, height);
        let [r, g, b, a] = p.light_color;
        let identity = [1., 0., 0., 0., 1., 0.];
        let (transform, policy) =
            environment.unwrap_or((identity, AuxiliarySampling::PRIMARY_GRID_LINEAR_CLAMP));
        let [u, v, tx, w, t, ty] =
            if policy.mapping == crate::AuxiliaryCoordinateMapping::FrameTransform {
                transform
            } else {
                identity
            };
        [
            inverse.x_axis.extend(p.offset[0] * aspect - ox * dx).to_array(),
            inverse.y_axis.extend(p.offset[1] - oy * dy).to_array(),
            inverse.z_axis.extend(p.radius).to_array(),
            [
                dx,
                dy,
                half_height,
                match p.side {
                    SurfaceSide::Both => 0.,
                    SurfaceSide::Outside => 1.,
                    SurfaceSide::Inside => 2.,
                },
            ],
            light.extend(p.light_intensity * 0.01 * a.clamp(0., 1.)).to_array(),
            [r, g, b, p.ambient * 0.01],
            [
                p.diffuse * 0.01,
                p.specular * 0.01,
                2. / (p.roughness * p.roughness) - 2.,
                p.metal * 0.01,
            ],
            [
                p.reflective * 0.01,
                f32::from(p.internal_shadows),
                f32::from(p.transparency_falloff),
                0.,
            ],
            [
                u,
                v,
                tx,
                f32::from(policy.filter == crate::AuxiliaryFilter::Nearest),
            ],
            [
                w,
                t,
                ty,
                f32::from(policy.out_of_bounds == crate::AuxiliaryOutOfBounds::Transparent),
            ],
        ]
    }
}

#[derive(Clone, Copy)]
struct Texture<'a> {
    width: i32,
    height: i32,
    pixels: &'a [[f32; 4]],
}
impl<'a> From<EffectFloatFrameView<'a>> for Texture<'a> {
    fn from(frame: EffectFloatFrameView<'a>) -> Self {
        Self {
            width: frame.extent().width() as i32,
            height: frame.extent().height() as i32,
            pixels: frame.pixels(),
        }
    }
}
impl Texture<'_> {
    /// Periodic longitude and clamped latitude. Filter associated samples
    /// before recovering the straight surface color.
    fn sample(self, uv: Vec2) -> Vec4 {
        if self.width <= 0 || self.height <= 0 {
            return Vec4::ZERO;
        }
        let xy = Vec2::new(uv.x - uv.x.floor(), uv.y.clamp(0., 1.))
            * Vec2::new(self.width as f32, self.height as f32)
            - Vec2::splat(0.5);
        let base = xy.floor();
        let f = xy - base;
        let load = |x: i32, y: i32| {
            let x = x.rem_euclid(self.width);
            let y = y.clamp(0, self.height - 1);
            let [r, g, b, a] = self.pixels[y as usize * self.width as usize + x as usize];
            Vec4::new(r * a, g * a, b * a, a)
        };
        let (x, y) = (base.x as i32, base.y as i32);
        let row = |j| load(x, j).lerp(load(x + 1, j), f.x);
        row(y).lerp(row(y + 1), f.y)
    }
}

struct Surface<'a> {
    source: Texture<'a>,
    environment: Texture<'a>,
    c: [Vec4; 10],
}

fn direction_uv(n: Vec3) -> Vec2 {
    let span = n.x.hypot(n.z);
    let longitude = if span <= 1e-7 { 0. } else { n.x.atan2(n.z) };
    Vec2::new(0.5 + longitude * (0.5 / PI), 0.5 - n.y.atan2(span) / PI)
}

impl Surface<'_> {
    fn radial(&self, p: Vec3) -> Vec3 {
        if self.c[3].z > 0. {
            Vec3::new(p.x, 0., p.z)
        } else {
            p
        }
    }
    fn in_height(&self, p: Vec3) -> bool {
        self.c[3].z == 0. || p.y.abs() <= self.c[3].z
    }
    fn uv(&self, p: Vec3) -> Vec2 {
        let half = self.c[3].z;
        if half > 0. {
            Vec2::new(0.5 + p.x.atan2(p.z) * (0.5 / PI), 0.5 - p.y / (2. * half))
        } else {
            direction_uv(p)
        }
    }
    fn visibility(&self, p: Vec3, light: Vec3) -> f32 {
        let radial = self.radial(light);
        let a = radial.length_squared();
        if a < 1e-12 {
            return 1.;
        }
        let distance = -2. * self.radial(p).dot(radial) / a;
        let other = p + distance * light;
        if distance > 1e-5 && self.in_height(other) {
            1. - self.source.sample(self.uv(other)).w
        } else {
            1.
        }
    }
    fn shade(&self, p: Vec3, inside: bool) -> Vec4 {
        if !self.in_height(p) {
            return Vec4::ZERO;
        }
        let texel = self.source.sample(self.uv(p));
        if texel.w <= 0. {
            return Vec4::ZERO;
        }
        let albedo = texel.truncate() / texel.w;
        let c = &self.c;
        let view = c[2].truncate();
        let normal = self.radial(p).normalize() * if inside { -1. } else { 1. };
        let light = c[4].truncate();
        let incidence = normal.dot(light).max(0.);
        let mut rgb = albedo * c[5].w;
        if incidence > 0. && c[4].w > 0. {
            let visibility = if inside && c[7].y > 0. {
                self.visibility(p, light)
            } else {
                1.
            };
            let half = (view + light).normalize_or_zero();
            let highlight = normal.dot(half).clamp(0., 1.).powf(c[6].z);
            let tint = Vec3::ONE.lerp(albedo, c[6].w);
            let direct = albedo * (c[6].x * incidence) + tint * (c[6].y * highlight);
            rgb += direct * c[5].truncate() * (c[4].w * visibility);
        }
        let facing = normal.dot(view).abs().min(1.);
        if c[7].x > 0. {
            let local = normal * (2. * normal.dot(view)) - view;
            let world = Vec3::new(
                local.dot(c[0].truncate()),
                local.dot(c[1].truncate()),
                local.dot(view),
            );
            let uv = direction_uv(world).extend(1.);
            let mapped = Vec2::new(c[8].truncate().dot(uv), c[9].truncate().dot(uv));
            let reflected =
                if c[9].w > 0. && (mapped.min_element() < 0. || mapped.max_element() > 1.) {
                    Vec4::ZERO
                } else if c[8].w > 0. {
                    let size = Vec2::new(
                        self.environment.width.max(1) as f32,
                        self.environment.height.max(1) as f32,
                    );
                    self.environment.sample(((mapped * size).floor() + Vec2::splat(0.5)) / size)
                } else {
                    self.environment.sample(mapped)
                };
            rgb = rgb * (1. - reflected.w * c[7].x) + reflected.truncate() * c[7].x;
        }
        let alpha = if c[7].z > 0. {
            texel.w + (1. - facing) * texel.w * (1. - texel.w)
        } else {
            texel.w
        };
        (rgb * alpha).extend(alpha)
    }

    fn trace(&self, position: Vec2) -> Vec4 {
        let c = &self.c;
        let screen = Vec2::new(position.x * c[3].x - c[0].w, c[1].w - position.y * c[3].y) / c[2].w;
        let p = c[0].truncate() * screen.x + c[1].truncate() * screen.y;
        let view = c[2].truncate();
        let (mid, disc) = if c[3].z > 0. {
            let d = self.radial(view);
            let a = d.length_squared();
            if a < 1e-12 {
                return Vec4::ZERO;
            }
            let mid = p - view * (self.radial(p).dot(d) / a);
            (mid, (1. - self.radial(mid).length_squared()) / a)
        } else {
            (p, 1. - screen.length_squared())
        };
        if disc < 0. {
            return Vec4::ZERO;
        }
        let delta = view * disc.sqrt();
        let mut result = Vec4::ZERO;
        if c[3].w != 2. {
            result = self.shade(mid + delta, false);
        }
        if c[3].w != 1. && result.w < 1. && (disc > 0. || c[3].w == 2.) {
            result += self.shade(mid - delta, true) * (1. - result.w);
        }
        result
    }
    fn pixel(&self, position: Vec2) -> [f32; 4] {
        if self.c[2].w == 0. {
            return [0.; 4];
        }
        let mut sum = Vec4::ZERO;
        for offset in [
            Vec2::new(-0.25, -0.25),
            Vec2::new(0.25, -0.25),
            Vec2::new(-0.25, 0.25),
            Vec2::new(0.25, 0.25),
        ] {
            sum += self.trace(position + offset);
        }
        if sum.w <= 0. {
            [0.; 4]
        } else {
            (sum.truncate() / sum.w).extend((sum.w * 0.25).min(1.)).to_array()
        }
    }
}

fn straight_format() -> EffectValueFormat {
    EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    )
}

/// Project a straight scene-linear frame with an optional environment.
pub fn surface_map_frame_f32(
    input: EffectFloatFrameView<'_>,
    environment: Option<AuxiliaryFloatFrame<'_>>,
    grade: SurfaceMapGrade,
) -> Result<EffectFloatFrame, EffectFloatFrameError> {
    let expected = straight_format();
    if input.format() != expected {
        return Err(EffectFloatFrameError::FormatMismatch { expected, actual: input.format() });
    }
    input.validate()?;
    let extent = input.extent();
    let environment = if grade.0.reflective > 0.0 {
        if let Some(environment) = environment {
            if environment.frame.format() != expected {
                return Err(EffectFloatFrameError::FormatMismatch {
                    expected,
                    actual: environment.frame.format(),
                });
            }
            environment.frame.validate()?;
        }
        environment.map(|frame| (frame, AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP))
    } else {
        None
    };
    let pixels = render_surface(
        input,
        EffectRasterBounds::from_extent(extent),
        environment,
        grade,
        &mut || Ok::<_, EffectFloatFrameError>(()),
    )?;
    EffectFloatFrame::from_pixels(extent, input.format(), input.sampling(), pixels)
}

pub(crate) fn apply_surface_map_controlled(
    input: EffectFloatFrame,
    source: EffectFrameExtent,
    environment: Option<(AuxiliaryFloatFrame<'_>, AuxiliarySampling)>,
    grade: SurfaceMapGrade,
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
        render_surface(input.view(), bounds, environment, grade, &mut checkpoint)?;
    input.set_format_after_write(input.format().with_alpha(ColorFrameAlpha::StraightCoverage));
    input.view().validate_controlled(&mut checkpoint)?;
    Ok(input)
}

pub(crate) fn render_surface<E: From<EffectFloatFrameError>>(
    input: EffectFloatFrameView<'_>,
    bounds: EffectRasterBounds,
    environment: Option<(AuxiliaryFloatFrame<'_>, AuxiliarySampling)>,
    grade: SurfaceMapGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let actual = input.extent();
    let [width, height] = [actual.width() as usize, actual.height() as usize];
    let pixels = width.checked_mul(height).ok_or(EffectFloatFrameError::ExtentOverflow)?;
    if pixels != input.pixels().len() {
        return Err(EffectFloatFrameError::ExtentMismatch {
            expected: pixels,
            actual: input.pixels().len(),
        }
        .into());
    }
    let bytes = pixels.checked_mul(16).ok_or(EffectFloatFrameError::ExtentOverflow)?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(pixels)
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable { required_bytes: bytes })?;
    if actual.is_empty() {
        return Ok(output);
    }
    let controls = grade.gpu_controls(
        bounds,
        input.sampling(),
        environment.map(|(map, policy)| (map.transform, policy)),
    );
    let surface = Surface {
        source: input.into(),
        environment: environment.map_or(input, |(map, _)| map.frame).into(),
        c: controls.map(Vec4::from_array),
    };
    for y in 0..height {
        for x in 0..width {
            if x.is_multiple_of(64) {
                checkpoint()?;
            }
            output.push(surface.pixel(Vec2::new(x as f32 + 0.5, y as f32 + 0.5)));
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests;
