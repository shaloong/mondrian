type Point = [f32; 2];
type Vec3 = [f32; 3];
type Color = [f32; 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LightType {
    None,
    Directional,
    Omni,
    Spotlight,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightParameters {
    pub enabled: bool,
    pub kind: LightType,
    pub color: Color,
    pub center: Point,
    pub major_radius: f32,
    pub minor_radius: f32,
    pub angle_degrees: f32,
    pub intensity: f32,
    pub focus: f32,
}

impl Default for LightParameters {
    fn default() -> Self {
        Self {
            enabled: false,
            kind: LightType::None,
            color: [1.0; 4],
            center: [0.5, 0.5],
            major_radius: 30.0,
            minor_radius: 20.0,
            angle_degrees: 225.0,
            intensity: 30.0,
            focus: 50.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceParameters {
    pub ambient_color: Color,
    pub ambient_intensity: f32,
    pub gloss: f32,
    pub material: f32,
    pub exposure: f32,
    pub bump_height: f32,
}

impl Default for SurfaceParameters {
    fn default() -> Self {
        Self {
            ambient_color: [1.0; 4],
            ambient_intensity: 20.0,
            gloss: 0.0,
            material: 45.0,
            exposure: 0.0,
            bump_height: 50.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Lens {
    axis: Point,
    inverse_radii: Point,
    focus: f32,
}

#[derive(Clone, Copy, Debug)]
enum LightGeometry {
    Directional(Vec3),
    Local {
        center: Point,
        origin: Vec3,
        lens: Lens,
    },
}

#[derive(Clone, Copy, Debug)]
struct PreparedLight {
    geometry: LightGeometry,
    rgb: Vec3,
    luma: f32,
    gain: f32,
}

#[derive(Debug)]
pub struct Lighting {
    lights: Vec<PreparedLight>,
    ambient: Vec3,
    gloss: f32,
    shininess: f32,
    material: f32,
    exposure_gain: f32,
    height_scale: f32,
}

#[derive(Clone, Copy)]
pub struct MapGrid {
    pub stage_to_map: [f32; 6],
    pub channel: u32,
    pub repeat_edges: bool,
    pub nearest: bool,
}

impl Lighting {
    /// Geometry is in physical source pixels with an origin at the reference layer's top-left.
    pub fn new(
        lights: [LightParameters; 5],
        surface: SurfaceParameters,
        size: Point,
        luma: Vec3,
    ) -> Self {
        let shorter = size[0].min(size[1]).max(1.0);
        let ambient = 0.01 * surface.ambient_intensity;
        let direct = (1.0 + ambient) / 1.2;
        let ambient_gain = (1.0 - ambient) / 0.8;
        let gloss = (surface.gloss + 100.0) / 200.0;
        let material = (surface.material + 100.0) / 200.0;
        let lights = lights
            .into_iter()
            .filter_map(|light| PreparedLight::new(light, size, shorter, direct, luma))
            .collect();
        Self {
            lights,
            ambient: rgb_of(surface.ambient_color)
                .map(|v| v * surface.ambient_color[3] * ambient_gain),
            gloss,
            shininess: (2.0 + 7.0 * gloss).exp2(),
            material,
            exposure_gain: (surface.exposure * 0.04).exp2(),
            height_scale: surface.bump_height * 0.0003 * shorter,
        }
    }

    /// Whether the evaluated lighting model needs height differences.
    pub fn requires_bump(&self) -> bool {
        self.height_scale != 0.0 && !self.lights.is_empty()
    }

    /// Pack physical lighting data and the bump sampling parameters for the shader.
    pub fn gpu_controls(
        &self,
        step: Point,
        stage_origin: Point,
        map: Option<MapGrid>,
    ) -> [[u32; 4]; 26] {
        let mut cells = [[0; 4]; 26];
        let [r, g, b] = self.ambient;
        cells[0] = [r, g, b, 0.0].map(f32::to_bits);
        cells[1] = [
            self.gloss,
            self.shininess,
            self.material,
            self.exposure_gain,
        ]
        .map(f32::to_bits);
        cells[2] = [step[0], step[1], stage_origin[0], stage_origin[1]].map(f32::to_bits);
        cells[5][0] = self.lights.len() as u32;
        if let Some(map) = map.filter(|_| self.requires_bump()) {
            let [a, b, x, c, d, y] = map.stage_to_map;
            cells[3] = [a, b, x, 0.0].map(f32::to_bits);
            cells[4] = [c, d, y, self.height_scale].map(f32::to_bits);
            cells[5][1] = 1;
            cells[5][2] = map.channel;
            cells[5][3] = u32::from(map.repeat_edges) | (u32::from(map.nearest) << 1);
        }
        for (output, light) in cells[6..].chunks_exact_mut(4).zip(&self.lights) {
            let [r, g, b] = light.rgb;
            let [center, form, origin] = match light.geometry {
                LightGeometry::Directional([x, y, z]) => {
                    [[0.0; 4], [0.0, 0.0, 0.0, light.gain], [x, y, z, 1.0]]
                }
                LightGeometry::Local { center, origin, lens } => [
                    [
                        center[0],
                        center[1],
                        lens.inverse_radii[0],
                        lens.inverse_radii[1],
                    ],
                    [lens.axis[0], lens.axis[1], lens.focus, light.gain],
                    [origin[0], origin[1], origin[2], 0.0],
                ],
            };
            output.copy_from_slice(
                &[center, form, origin, [r, g, b, light.luma]].map(|cell| cell.map(f32::to_bits)),
            );
        }
        cells
    }

    /// Estimate the surface normal from horizontal and vertical height neighbors.
    pub fn normal(&self, left_right: Point, upper_lower: Point, physical_step: Point) -> Vec3 {
        let scale = -0.5 * self.height_scale;
        let dx = scale * (left_right[1] - left_right[0]) / physical_step[0];
        let dy = scale * (upper_lower[1] - upper_lower[0]) / physical_step[1];
        normalized([dx, dy, 1.0])
    }

    /// Evaluate direct and material lighting at a surface point with the given normal.
    pub fn shade(&self, source: Color, point: Point, normal: Vec3) -> Color {
        let [r, g, b, alpha] = source;
        if alpha <= 0.0 {
            return source;
        }
        let mut albedo_coefficient = self.ambient;
        let mut reflected_light = [0.0; 3];
        for light in &self.lights {
            let (direction, ink) = light.at(point);
            let diffuse = dot(normal, direction).max(0.0);
            if diffuse == 0.0 || ink == 0.0 {
                continue;
            }
            let half = normalized([direction[0], direction[1], direction[2] + 1.0]);
            let highlight = dot(normal, half).clamp(0.0, 1.0).powf(self.shininess) * self.gloss;
            for c in 0..3 {
                albedo_coefficient[c] +=
                    ink * (light.rgb[c] * diffuse + self.material * light.luma * highlight);
                reflected_light[c] += ink * (1.0 - self.material) * light.rgb[c] * highlight;
            }
        }
        let mixed = [r, g, b];
        let [r, g, b] = std::array::from_fn(|c| {
            mixed[c]
                .mul_add(
                    albedo_coefficient[c] * self.exposure_gain,
                    reflected_light[c] * self.exposure_gain,
                )
                .clamp(-f32::MAX, f32::MAX)
        });
        [r, g, b, alpha]
    }
}

impl PreparedLight {
    fn new(
        light: LightParameters,
        size: Point,
        shorter: f32,
        direct: f32,
        luma: Vec3,
    ) -> Option<Self> {
        let gain = light.intensity * light.color[3] * 0.01 * direct;
        if !light.enabled || light.kind == LightType::None || gain == 0.0 {
            return None;
        }
        let rotation = light.angle_degrees.rem_euclid(360.0).to_radians();
        let (sin, cos) = rotation.sin_cos();
        let axis = [cos, sin];
        let rgb = rgb_of(light.color);
        let luma = dot(rgb, luma);
        if light.kind == LightType::Directional {
            let reach = light.major_radius * 0.01;
            let direction = normalized([axis[0] * reach, axis[1] * reach, 1.0]);
            let gain = gain / (1.0 + 3.0 * reach * reach);
            return Some(Self {
                geometry: LightGeometry::Directional(direction),
                rgb,
                luma,
                gain,
            });
        }
        let spot = light.kind == LightType::Spotlight;
        let minor = if spot {
            light.minor_radius
        } else {
            light.major_radius
        };
        let long = light.major_radius.max(minor) * 0.01 * shorter;
        let narrow = minor * 0.01 * shorter;
        if long <= 0.0 || narrow <= 0.0 {
            return None;
        }
        let center: Point = std::array::from_fn(|c| size[c] * light.center[c]);
        let throw = if spot { long * 0.65 } else { 0.0 };
        let lens = Lens {
            axis,
            inverse_radii: [1.0 / long, 1.0 / narrow],
            focus: if spot { light.focus * 0.01 } else { 0.0 },
        };
        let origin = [
            center[0] - axis[0] * throw,
            center[1] - axis[1] * throw,
            long * 0.75,
        ];
        Some(Self {
            geometry: LightGeometry::Local { center, origin, lens },
            rgb,
            luma,
            gain,
        })
    }

    fn at(self, point: Point) -> (Vec3, f32) {
        match self.geometry {
            LightGeometry::Directional(direction) => (direction, self.gain),
            LightGeometry::Local { center, origin, lens } => {
                let [x, y] = [point[0] - center[0], point[1] - center[1]];
                let [cos, sin] = lens.axis;
                let major = (x * cos + y * sin) * lens.inverse_radii[0];
                let minor = (-x * sin + y * cos) * lens.inverse_radii[1];
                let q = major * major + minor * minor;
                if q >= 1.0 {
                    return ([0.0, 0.0, 1.0], 0.0);
                }
                let slope = ((q.sqrt() - lens.focus) / (1.0 - lens.focus).max(f32::EPSILON))
                    .clamp(0.0, 1.0);
                let envelope = 1.0 - slope * slope * (3.0 - 2.0 * slope);
                let direction = normalized([origin[0] - point[0], origin[1] - point[1], origin[2]]);
                (direction, self.gain * envelope)
            }
        }
    }
}

fn rgb_of([r, g, b, _]: Color) -> Vec3 {
    [r, g, b]
}

fn dot([x, y, z]: Vec3, [a, b, c]: Vec3) -> f32 {
    (x * a + y * b) + z * c
}

fn normalized(value: Vec3) -> Vec3 {
    let max = value.into_iter().map(f32::abs).fold(0.0, f32::max);
    if max == 0.0 {
        return [0.0, 0.0, 1.0];
    }
    let p = value.map(|component| component / max);
    let length = dot(p, p).sqrt();
    p.map(|component| component / length)
}

#[cfg(test)]
mod tests {
    use super::*;
    const SIZE: Point = [200.0, 100.0];
    const FLAT: Vec3 = [0.0, 0.0, 1.0];
    const LUMA: Vec3 = [0.2126, 0.7152, 0.0722];

    fn active(kind: LightType) -> LightParameters {
        LightParameters { enabled: true, kind, ..LightParameters::default() }
    }

    #[test]
    fn default_ambient_preserves_hdr_and_keeps_hidden_rgb() {
        let lighting = Lighting::new(
            [LightParameters::default(); 5],
            SurfaceParameters::default(),
            SIZE,
            LUMA,
        );
        for color in [[8.0, -0.7, 2.0, 0.2], [3.0, 0.2, -2.0, 0.0]] {
            assert_eq!(lighting.shade(color, [10.0, 20.0], FLAT), color);
        }
        assert!(!lighting.requires_bump());
    }

    #[test]
    fn varying_ambient_honors_both_endpoints() {
        let rgb = [2.0, 1.0, 0.5, 0.25];
        let lights = [active(LightType::Directional); 5];
        let no_direct = Lighting::new(
            lights,
            SurfaceParameters { ambient_intensity: -100.0, ..Default::default() },
            SIZE,
            LUMA,
        );
        assert!(!no_direct.requires_bump());
        assert_eq!(
            no_direct.shade(rgb, [100.0, 50.0], FLAT),
            [5.0, 2.5, 1.25, 0.25]
        );
        let no_ambient = Lighting::new(
            [LightParameters::default(); 5],
            SurfaceParameters { ambient_intensity: 100.0, ..Default::default() },
            SIZE,
            LUMA,
        );
        assert_eq!(
            no_ambient.shade(rgb, [100.0, 50.0], FLAT),
            [0.0, 0.0, 0.0, 0.25]
        );
    }

    #[test]
    fn directional_ignores_position_and_spotlight_has_rotating_elliptic_support() {
        let source = [1.0, 0.5, 1.6, 1.0];
        let directional = Lighting::new(
            [active(LightType::Directional); 5],
            SurfaceParameters::default(),
            SIZE,
            LUMA,
        );
        assert_eq!(
            directional.shade(source, [0.0, 0.0], FLAT),
            directional.shade(source, [100.0, 70.0], FLAT)
        );
        let spot = LightParameters { angle_degrees: 0.0, ..active(LightType::Spotlight) };
        let spot_x = Lighting::new([spot; 5], SurfaceParameters::default(), SIZE, LUMA);
        let spot_y = Lighting::new(
            [LightParameters { angle_degrees: 90.0, ..spot }; 5],
            SurfaceParameters::default(),
            SIZE,
            LUMA,
        );
        assert!(spot_x.shade(source, [125.0, 50.0], FLAT)[0] > source[0]);
        assert_eq!(spot_y.shade(source, [125.0, 50.0], FLAT), source);
    }

    #[test]
    fn signed_height_reverses_the_gradient_normal_and_preserves_handedness() {
        let lights = [active(LightType::Directional); 5];
        let positive = Lighting::new(lights, SurfaceParameters::default(), SIZE, LUMA);
        let negative = Lighting::new(
            lights,
            SurfaceParameters { bump_height: -50.0, ..Default::default() },
            SIZE,
            LUMA,
        );
        let norm = |lighting: &Lighting| lighting.normal([0.1, 0.7], [0.6, 0.2], [1.25, 0.5]);
        assert!(positive.requires_bump() && negative.requires_bump());
        let p = norm(&positive);
        let q = norm(&negative);
        assert!(p[0] < 0.0 && p[1] > 0.0 && p[2] > 0.0);
        assert_eq!([-p[0], -p[1], p[2]], q);
        let omni = Lighting::new(
            [active(LightType::Omni); 5],
            SurfaceParameters::default(),
            SIZE,
            LUMA,
        );
        assert!(omni.shade([0.5; 4], [100.0, 50.0], p)[0] > 0.5);
        assert_eq!(omni.shade([0.5; 4], [141.0, 50.0], p), [0.5; 4]);
    }

    #[test]
    fn uniform_packs_only_active_lights_and_the_delivered_map_affine() {
        let mut lights = [LightParameters::default(); 5];
        lights[1] = active(LightType::Directional);
        lights[3] = active(LightType::Spotlight);
        let settings = Lighting::new(lights, SurfaceParameters::default(), SIZE, LUMA);
        let grid = MapGrid {
            stage_to_map: [0.011, 0.001, 0.11, -0.001, 0.013, 0.23],
            channel: 3,
            repeat_edges: true,
            nearest: false,
        };
        let cells = settings.gpu_controls([2.0, 1.5], [-1.5, -2.0], Some(grid));
        assert_eq!(cells[2].map(f32::from_bits), [2.0, 1.5, -1.5, -2.0]);
        assert_eq!(cells[5], [2, 1, 3, 1]);
        assert_eq!(f32::from_bits(cells[8][3]), 1.0);
        assert_eq!(f32::from_bits(cells[12][3]), 0.0);
        assert_eq!(cells[14..], [[0; 4]; 12]);
    }
}
