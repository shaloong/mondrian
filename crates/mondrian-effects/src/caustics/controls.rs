//! One projection and constants implementation for host and device.

use super::{raster_len, CausticsError, CausticsGrade, Fit, Light, Lighting};
use crate::{EffectFrameExtent, IDENTITY_AFFINE};
use mondrian_core::ImageSampling;

/// Physical source grid plus a post-placement affine in normalized coordinates.
#[derive(Clone, Copy, Debug)]
pub struct CausticsRaster {
    /// Actual source pixels.
    pub extent: EffectFrameExtent,
    /// Render scale and pixel aspect of this particular input.
    pub sampling: ImageSampling,
    /// Affine rows in u, v, offset order.
    pub transform: [f32; 6],
}

/// Prepared constants for the complete raster. Linear transforms are
/// precomposed once in double precision to preserve the identity grid.
#[derive(Clone, Copy, Debug)]
pub struct CausticsControls {
    pub(super) bottom: [[f32; 4]; 2],
    pub(super) water: [[f32; 4]; 2],
    pub(super) sky: [[f32; 4]; 2],
    pub(super) slope: [f32; 4],
    pub(super) optics: [f32; 4],
    pub(super) sampling: [f32; 4],
    pub(super) paint: [f32; 4],
    pub(super) light: [f32; 4],
    pub(super) lamp: [f32; 4],
    pub(super) material: [f32; 4],
    pub(super) grid: [f32; 4],
    pub(super) filter: [f32; 4],
    pub(super) luminance: [f32; 4],
    pub(super) incident: [f32; 16],
    pub(super) world: [[f32; 4]; 2],
    pub(super) gradient: [f32; 4],
    pub(super) environment: [f32; 4],
}

impl CausticsControls {
    /// Uniform cells in shader order.
    pub fn cells(&self) -> [[f32; 4]; 24] {
        [
            self.bottom[0],
            self.bottom[1],
            self.water[0],
            self.water[1],
            self.sky[0],
            self.sky[1],
            self.slope,
            self.optics,
            self.sampling,
            self.paint,
            self.light,
            self.lamp,
            self.material,
            self.grid,
            self.filter,
            self.luminance,
            std::array::from_fn(|i| self.incident[i]),
            std::array::from_fn(|i| self.incident[4 + i]),
            std::array::from_fn(|i| self.incident[8 + i]),
            std::array::from_fn(|i| self.incident[12 + i]),
            self.world[0],
            self.world[1],
            self.gradient,
            self.environment,
        ]
    }
}

fn pixel_size(sampling: ImageSampling) -> [f64; 2] {
    let [x, y] = sampling.render_scale();
    let par = sampling.sample_aspect_ratio();
    [
        f64::from(par.numerator()) / f64::from(par.denominator()) * x.den as f64 / x.num as f64,
        y.den as f64 / y.num as f64,
    ]
}

impl CausticsRaster {
    fn dimensions(self) -> [f64; 2] {
        [
            f64::from(self.extent.width()),
            f64::from(self.extent.height()),
        ]
    }

    // Map output texel indices (centres at integral coordinates) to
    // source texel indices. Negative zoom inverts about the image centre.
    fn projection(
        self,
        output: Self,
        fit: Fit,
        scale: f32,
        mode: u8,
    ) -> Result<[[f32; 4]; 2], CausticsError> {
        if self.extent.is_empty() || !self.transform.into_iter().all(f32::is_finite) {
            return Err(CausticsError::Geometry);
        }
        let size = self.dimensions();
        let dst = output.dimensions();
        let pitch = pixel_size(self.sampling);
        let grid = pixel_size(output.sampling);
        let gain = std::array::from_fn::<_, 2, _>(|i| {
            let span = match fit {
                Fit::Stretch => dst[i],
                Fit::Center => size[i] * pitch[i] / grid[i],
            };
            if scale == 0. {
                0.
            } else {
                1. / (span * f64::from(scale))
            }
        });
        let mut rows = [[0.; 4]; 2];
        for (i, [a, b, t]) in self
            .transform
            .chunks_exact(3)
            .map(|r| [r[0], r[1], r[2]].map(f64::from))
            .enumerate()
        {
            let x = a * size[i] * gain[0];
            let y = b * size[i] * gain[1];
            let bias =
                (0.5 * (a + b) + t) * size[i] - 0.5 - 0.5 * (x * (dst[0] - 1.) + y * (dst[1] - 1.));
            rows[i] = [x as f32, y as f32, bias as f32, f32::from(mode)];
            if !rows[i].iter().all(|v| v.is_finite() && v.abs() <= 1e18) {
                return Err(CausticsError::Geometry);
            }
        }
        Ok(rows)
    }
}
impl CausticsGrade {
    /// True if height and smoothing passes are required.
    pub fn has_surface(&self, water_bound: bool) -> bool {
        water_bound && self.parameters.wave_height > 0.
    }

    /// The constant-flux case is exact and does not need atomics.
    pub fn projects_light(&self, water_bound: bool) -> bool {
        let p = &self.parameters;
        self.has_surface(water_bound)
            && p.water_depth > 0.
            && p.refractive_index > 1.
            && p.caustics_strength > 0.
            && p.diffuse > 0.
            && p.light_intensity > 0.
            && (!self.uses_composition_lights() || self.requires_projection())
    }

    /// Bind role projections and material parameters to the actual images.
    pub fn controls(
        &self,
        extent: EffectFrameExtent,
        sampling: ImageSampling,
        sources: [Option<CausticsRaster>; 3],
    ) -> Result<CausticsControls, CausticsError> {
        self.validate_lighting()?;
        let count = raster_len(extent)?;
        let p = &self.parameters;
        let output = CausticsRaster { extent, sampling, transform: IDENTITY_AFFINE };
        let [bottom, water, sky] = sources;
        let flat = !self.has_surface(water.is_some());
        let projection = self.projects_light(water.is_some());
        let [x, y] = pixel_size(sampling);
        let h = y * f64::from(extent.height());
        let height_in_pixels = [(h / x) as f32, extent.height() as f32];
        let grid = [(x / h) as f32, (y / h) as f32];
        // Coordinate arithmetic and shader wrapping stay finite even for
        // small zoom factors. Reject unrepresentable sampling before upload.
        if !(1e-8..=1e8).contains(&x)
            || !(1e-8..=1e8).contains(&y)
            || !(1e-8..=1e8).contains(&height_in_pixels[0])
        {
            return Err(CausticsError::Geometry);
        }
        let par = sampling.sample_aspect_ratio();
        let lx = (f64::from(p.light_position[0]) * f64::from(par.numerator())
            / f64::from(par.denominator())
            / h) as f32;
        let ly = (f64::from(p.light_position[1]) / h) as f32;
        if !self.uses_composition_lights() && ![lx, ly].iter().all(|n| n.abs() <= 1e12) {
            return Err(CausticsError::Geometry);
        }
        let [gx, gy] = height_in_pixels.map(|v| {
            if flat {
                0.
            } else {
                v * p.wave_height * (0.5 / 65535.)
            }
        });
        let [dx, dy] = height_in_pixels.map(|v| v * p.water_depth);
        let [sx, sy] = height_in_pixels.map(|v| v * p.sky_convergence);
        let radius = (p.smoothing * 256.).round() as u32;
        let [r, g, b, a] = p.surface_color;
        let [lr, lg, lb, la] = p.light_color;
        let photons = if count < 1 << 24 { 256. } else { 64. };
        let position = match p.light_type {
            Light::Point => [lx, ly, p.light_height, 1.],
            Light::Distant => [
                lx - 0.5 * grid[0] * extent.width() as f32,
                ly - 0.5,
                p.light_height,
                0.,
            ],
            Light::Overhead | Light::FirstSequence => [0., 0., 1., 0.],
        };
        let mut lamp = [lr, lg, lb, p.light_intensity * la];
        let mut world = [[0.; 4]; 2];
        let mut gradient = [1., 0., 0., 1.];
        let mut incident = [0.; 16];
        let mut environment = [1., 1., 1., 0.];
        match self.lighting {
            Lighting::Local => {}
            Lighting::Pending => return Err(CausticsError::MissingSceneLights),
            Lighting::Empty => lamp = [0.; 4],
            Lighting::First { light, projection } => {
                incident = *light.packed();
                for i in 0..3 {
                    lamp[i] *= incident[i];
                }
                if light.is_ambient() {
                    environment = [lamp[0] * lamp[3], lamp[1] * lamp[3], lamp[2] * lamp[3], 0.];
                    lamp = [0.; 4];
                } else {
                    let transform = projection.ok_or(CausticsError::MissingProjection)?;
                    let [a, b, tx, c, d, ty] = transform.affine();
                    world = [[a, b, tx, 1.], [c, d, ty, 0.]];
                    // The surface gradient was computed in local physical units.
                    // Convert it with the inverse transpose of the physical map.
                    let [u, v, w, t] = transform.normal_gradient();
                    gradient = [u * x as f32, v * y as f32, w * x as f32, t * y as f32];
                    if !world.iter().flatten().chain(gradient.iter()).all(|v| v.abs() <= 1e12) {
                        return Err(CausticsError::Geometry);
                    }
                }
            }
        }
        Ok(CausticsControls {
            bottom: bottom.unwrap_or(output).projection(
                output,
                p.bottom_fit,
                p.bottom_scale,
                p.bottom_repeat as u8,
            )?,
            water: water.unwrap_or(output).projection(output, Fit::Stretch, 1., 0)?,
            sky: sky.unwrap_or(output).projection(
                output,
                p.sky_fit,
                p.sky_scale,
                p.sky_repeat as u8,
            )?,
            slope: [gx, gy, dx, dy],
            optics: [
                1. / p.refractive_index,
                if projection { p.caustics_strength } else { 0. },
                sx,
                sy,
            ],
            sampling: [
                (f64::from(p.blur) / x) as f32,
                (f64::from(p.blur) / y) as f32,
                if sky.is_some() { p.sky_intensity } else { 0. },
                photons,
            ],
            paint: [r, g, b, p.surface_opacity * a],
            light: position,
            lamp,
            world,
            gradient,
            incident,
            environment,
            material: [p.ambient, p.diffuse, p.specular, p.highlight_sharpness],
            grid: [
                grid[0],
                grid[1],
                extent.width() as f32,
                extent.height() as f32,
            ],
            filter: [(radius / 256) as f32, (radius % 256) as f32, 0., 0.],
            luminance: {
                let [x, y, z] = p.working_space.luminance_coefficients();
                [x, y, z, 0.]
            },
        })
    }
}
