//! Resolution-bound, pre-raster group geometry. Author parameters never
//! become a bitmap operation and do not change the Clip's own transform.
use crate::{Resolution, SampleAspectRatio};
use std::hash::{Hash, Hasher};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VectorMotionParameters {
    /// Fraction of the full author canvas.
    pub position: [f64; 2],
    /// Vertical scale in percent. Also the horizontal scale when locked.
    pub scale: f64,
    /// Independent horizontal scale in percent, retained while locked.
    pub scale_width: f64,
    pub uniform_scale: bool,
    /// Clockwise degrees on the display plane.
    pub rotation: f64,
    /// Fraction of the full author canvas, independent of each glyph's crop.
    pub anchor: [f64; 2],
}

impl Default for VectorMotionParameters {
    fn default() -> Self {
        Self {
            position: [0.5; 2],
            scale: 100.,
            scale_width: 100.,
            uniform_scale: true,
            rotation: 0.,
            anchor: [0.5; 2],
        }
    }
}

impl VectorMotionParameters {
    pub const MAX_COORDINATE: f64 = 100.;
    pub const MAX_SCALE: f64 = 10000.;
    pub const MAX_ROTATION: f64 = 1e9;

    /// Bind the six controls in display units, then return an affine on the
    /// full-resolution author grid. Pixel aspect belongs to the owner.
    pub fn project(
        self,
        resolution: Resolution,
        ratio: SampleAspectRatio,
    ) -> Option<VectorGroupTransform> {
        let [w, h] = [resolution.width, resolution.height].map(f64::from);
        let par = f64::from(ratio.numerator()) / f64::from(ratio.denominator());
        if w == 0.
            || h == 0.
            || !par.is_finite()
            || par <= 0.
            || !self
                .position
                .into_iter()
                .chain(self.anchor)
                .all(|v| v.abs() <= Self::MAX_COORDINATE)
            || ![self.scale, self.scale_width].into_iter().all(|v| v.abs() <= Self::MAX_SCALE)
            || !(-Self::MAX_ROTATION..=Self::MAX_ROTATION).contains(&self.rotation)
        {
            return None;
        }
        let sy = self.scale / 100.;
        let sx = if self.uniform_scale {
            sy
        } else {
            self.scale_width / 100.
        };
        if sx == 0. || sy == 0. {
            return Some(VectorGroupTransform::EMPTY);
        }
        let angle = self.rotation.rem_euclid(360.);
        let (sin, cos) = match angle {
            0. | 360. => (0., 1.),
            90. => (1., 0.),
            180. => (0., -1.),
            270. => (-1., 0.),
            _ => angle.to_radians().sin_cos(),
        };
        let [a, b, c, d] = [cos * sx, -sin * sy / par, sin * sx * par, cos * sy];
        let [x, y] = [self.anchor[0] * w, self.anchor[1] * h];
        let tx = self.position[0] * w - a * x - b * y;
        let ty = self.position[1] * h - c * x - d * y;
        VectorGroupTransform::validated([a, b, tx, c, d, ty])
    }
}

/// Finite forward transform in author pixels. A collapsed group is empty,
/// including its background and shadow. The transform is never inverted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VectorGroupTransform([f64; 6]);

impl Default for VectorGroupTransform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

// Only finite matrices with normalized signed zero enter this type.
impl Eq for VectorGroupTransform {}
impl Hash for VectorGroupTransform {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.map(f64::to_bits).hash(state);
    }
}

impl VectorGroupTransform {
    pub const IDENTITY: Self = Self([1., 0., 0., 0., 1., 0.]);
    const EMPTY: Self = Self([0.; 6]);
    fn validated(matrix: [f64; 6]) -> Option<Self> {
        if matrix.iter().any(|v| !v.is_finite() || v.abs() > 1e12) {
            return None;
        }
        let [a, b, _, c, d, _] = matrix;
        let det = a * d - b * c;
        if det == 0. {
            return None;
        }
        Some(Self(matrix.map(|v| if v == 0. { 0. } else { v })))
    }

    pub const fn coefficients(self) -> [f64; 6] {
        self.0
    }
    pub fn is_identity(self) -> bool {
        self == Self::IDENTITY
    }
    pub fn is_empty(self) -> bool {
        self == Self::EMPTY
    }

    /// Apply this group first, then the next, without an intermediate crop.
    pub fn then(self, next: Self) -> Option<Self> {
        if self.is_empty() || next.is_empty() {
            return Some(Self::EMPTY);
        }
        let [a, b, x, c, d, y] = self.0;
        let [u, v, p, r, s, q] = next.0;
        Self::validated([
            u * a + v * c,
            u * b + v * d,
            u * x + v * y + p,
            r * a + s * c,
            r * b + s * d,
            r * x + s * y + q,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn project(p: VectorMotionParameters) -> VectorGroupTransform {
        p.project(
            Resolution { width: 200, height: 100 },
            SampleAspectRatio::new(2, 1).unwrap(),
        )
        .unwrap()
    }
    #[test]
    fn vector_motion_rotates_on_the_display_plane_and_composes_in_author_order() {
        let base = VectorMotionParameters::default();
        assert!(project(base).is_identity());
        let rotation = project(VectorMotionParameters { rotation: 90., ..base });
        assert_eq!(rotation.coefficients(), [0., -0.5, 125., 2., 0., -150.]);
        let translate = project(VectorMotionParameters { position: [0.75, 0.5], ..base });
        assert_eq!(
            rotation.then(translate).unwrap().coefficients(),
            [0., -0.5, 175., 2., 0., -150.]
        );
        assert_eq!(
            translate.then(rotation).unwrap().coefficients(),
            [0., -0.5, 125., 2., 0., -50.]
        );
        assert!(rotation
            .then(project(VectorMotionParameters { rotation: -90., ..base }))
            .unwrap()
            .is_identity());
    }
    #[test]
    fn vector_motion_lock_mirroring_collapse_and_admission_are_explicit() {
        let p = VectorMotionParameters {
            scale_width: -200.,
            rotation: 720.,
            ..Default::default()
        };
        assert!(project(p).is_identity());
        let mirror = project(VectorMotionParameters { uniform_scale: false, ..p });
        assert_eq!(mirror.coefficients(), [-2., 0., 300., 0., 1., 0.]);
        let empty = project(VectorMotionParameters { scale: 0., ..p });
        assert!(empty.then(mirror).unwrap().is_empty());
        for invalid in [f64::NAN, f64::INFINITY, 10001., -10001.] {
            let p = VectorMotionParameters { scale: invalid, ..p };
            assert!(p
                .project(
                    Resolution { width: 1, height: 1 },
                    SampleAspectRatio::SQUARE
                )
                .is_none());
        }
    }
}
