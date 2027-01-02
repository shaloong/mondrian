use super::lighting::{LightParameters, LightType, Lighting, SurfaceParameters};
use std::hash::{Hash, Hasher};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum BumpChannel {
    Red,
    Green,
    Blue,
    Alpha,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightingParameters {
    pub lights: [LightParameters; 5],
    pub surface: SurfaceParameters,
    pub bump_channel: BumpChannel,
    pub luminance: [f32; 3],
}

impl Default for LightingParameters {
    fn default() -> Self {
        let mut lights = [LightParameters::default(); 5];
        lights[0].kind = LightType::Spotlight;
        Self {
            lights,
            surface: SurfaceParameters::default(),
            bump_channel: BumpChannel::Red,
            luminance: [0.2126, 0.7152, 0.0722],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightingError {
    LightRange { slot: usize },
    SurfaceRange,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightingGrade(LightingParameters);

impl LightingGrade {
    /// Validate light sources, material response and bump controls.
    pub fn new(parameters: LightingParameters) -> Result<Self, LightingError> {
        for (slot, light) in parameters.lights.iter().enumerate() {
            if !valid_color(light.color)
                || !light.angle_degrees.is_finite()
                || !light.center.into_iter().all(|v| (-16.0..=16.0).contains(&v))
                || ![light.major_radius, light.minor_radius, light.focus]
                    .into_iter()
                    .all(|v| (0.0..=100.0).contains(&v))
                || !(-100.0..=100.0).contains(&light.intensity)
            {
                return Err(LightingError::LightRange { slot });
            }
        }
        let s = parameters.surface;
        if !valid_color(s.ambient_color)
            || !parameters.luminance.into_iter().all(|v| (0.0..=1.0).contains(&v))
            || ![
                s.ambient_intensity,
                s.gloss,
                s.material,
                s.exposure,
                s.bump_height,
            ]
            .into_iter()
            .all(|v| (-100.0..=100.0).contains(&v))
        {
            return Err(LightingError::SurfaceRange);
        }
        Ok(Self(parameters))
    }

    /// Whether any direct light contributes to the material.
    pub fn has_direct_light(self) -> bool {
        self.0.surface.ambient_intensity > -100.0
            && self.0.lights.into_iter().any(|light| {
                light.enabled
                    && light.color[3] > 0.0
                    && light.intensity != 0.0
                    && match light.kind {
                        LightType::None => false,
                        LightType::Directional => true,
                        LightType::Omni => light.major_radius > 0.0,
                        LightType::Spotlight => light.minor_radius > 0.0,
                    }
            })
    }

    /// Whether the surface normal depends on a bump sample.
    pub fn uses_bump(self) -> bool {
        self.0.surface.bump_height != 0.0 && self.has_direct_light()
    }

    /// Whether shading preserves the original RGB values.
    pub fn is_identity(self) -> bool {
        let surface = self.0.surface;
        !self.has_direct_light()
            && surface.exposure == 0.0
            && surface.ambient_intensity == 20.0
            && surface.ambient_color == [1.0; 4]
    }

    /// Channel index used to read surface height.
    pub fn bump_channel(self) -> usize {
        self.0.bump_channel as usize
    }

    /// Resolve the light positions and surface response for the physical extent.
    pub fn evaluate(self, physical_extent: [f32; 2]) -> Lighting {
        Lighting::new(
            self.0.lights,
            self.0.surface,
            physical_extent,
            self.0.luminance,
        )
    }

    /// Hash the validated lighting controls for effect identity.
    pub fn hash_state(self, state: &mut impl Hasher) {
        let p = self.0;
        p.bump_channel.hash(state);
        for light in p.lights {
            (light.kind, light.enabled).hash(state);
            light
                .color
                .into_iter()
                .chain(light.center)
                .chain([
                    light.major_radius,
                    light.minor_radius,
                    light.angle_degrees,
                    light.intensity,
                    light.focus,
                ])
                .for_each(|value| value.to_bits().hash(state));
        }
        let s = p.surface;
        s.ambient_color
            .into_iter()
            .chain(p.luminance)
            .chain([
                s.ambient_intensity,
                s.gloss,
                s.material,
                s.exposure,
                s.bump_height,
            ])
            .for_each(|value| value.to_bits().hash(state));
    }
}

fn valid_color(color: [f32; 4]) -> bool {
    (0.0..=1.0).contains(&color[3]) && color[..3].iter().all(|v| (-1.0e6..=1.0e6).contains(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dormant_maps_and_ambient_are_identity_for_the_authored_defaults() {
        let mut p = LightingParameters::default();
        let unbound = LightingGrade::new(p).unwrap();
        assert!(unbound.is_identity() && !unbound.uses_bump());
        p.lights[0].enabled = true;
        let bump = LightingGrade::new(p).unwrap();
        assert!(bump.uses_bump() && !bump.is_identity());
        assert_ne!(unbound, bump);
        let fingerprint = |grade: LightingGrade| {
            let mut state = std::hash::DefaultHasher::new();
            grade.hash_state(&mut state);
            state.finish()
        };
        assert_ne!(fingerprint(unbound), fingerprint(bump));
        p.surface.bump_height = 0.0;
        p.bump_channel = BumpChannel::Blue;
        let flat = LightingGrade::new(p).unwrap();
        assert!(!flat.uses_bump() && !flat.is_identity());
        assert_eq!(flat.bump_channel(), 2);
        assert!(!flat.evaluate([60.0, 55.0]).requires_bump());
        p.bump_channel = BumpChannel::Green;
        assert_eq!(LightingGrade::new(p).unwrap().bump_channel(), 1);
        p.bump_channel = BumpChannel::Alpha;
        assert_eq!(LightingGrade::new(p).unwrap().bump_channel(), 3);
    }

    #[test]
    fn invalid_controls_identify_the_author_field_group() {
        let mut p = LightingParameters::default();
        p.lights[3].focus = f32::NAN;
        assert_eq!(
            LightingGrade::new(p),
            Err(LightingError::LightRange { slot: 3 })
        );
        p.lights[3].focus = 50.0;
        p.surface.ambient_color[3] = 1.01;
        assert_eq!(LightingGrade::new(p), Err(LightingError::SurfaceRange));
    }
}
