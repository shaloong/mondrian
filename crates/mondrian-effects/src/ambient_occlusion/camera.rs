//! Camera intrinsics refer to the original display window. The origin is
//! the upper-left pixel boundary and the first pixel center is (0.5, 0.5).

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Eye {
    Default,
    Left,
    Right,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Camera {
    FromFile,
    Manual(Intrinsics),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct CameraRequest {
    pub camera: Camera,
    pub eye: Eye,
    /// Requires unambiguous alignment with the default RGB view.
    pub composite: bool,
}

impl CameraRequest {
    pub fn identity(self) -> [u8; 32] {
        let mut key = [0; 32];
        key[0] = match self.eye {
            Eye::Default => 0,
            Eye::Left => 1,
            Eye::Right => 2,
        };
        key[1] = u8::from(self.composite);
        if let Camera::Manual(intrinsics) = self.camera {
            key[2] = 1;
            for (chunk, bits) in key[3..19].chunks_exact_mut(4).zip(intrinsics.0) {
                chunk.copy_from_slice(&bits.to_le_bytes());
            }
        }
        key
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProjectionError {
    #[error("camera requires positive focal lengths and finite pixel coordinates")]
    InvalidIntrinsics,
    #[error("missing per-view perspective matrices, specify manual camera intrinsics")]
    Missing,
    #[error("camera transform is singular or non-finite")]
    Singular,
    #[error("expected an axis-aligned pinhole camera looking along positive Z")]
    Unsupported,
    #[error("camera intrinsics cannot resolve the original pixel grid")]
    UnresolvedGrid,
}

/// The bit representation preserves cache identity without admitting NaNs
/// or distinct representations of the same zero principal coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Intrinsics([u32; 4]);

impl Intrinsics {
    pub fn new(fx: f32, fy: f32, cx: f32, cy: f32) -> Result<Self, ProjectionError> {
        let values = [fx, fy, cx, cy];
        if !values.into_iter().all(f32::is_finite) || fx <= 0. || fy <= 0. {
            return Err(ProjectionError::InvalidIntrinsics);
        }
        Ok(Self(values.map(|x| if x == 0. { 0 } else { x.to_bits() })))
    }

    pub fn pixels(self) -> [f32; 4] {
        self.0.map(f32::from_bits)
    }

    /// Recover camera-to-NDC from the two row-vector transforms. Never
    /// transpose a mismatched matrix or infer the projection from focus.
    pub fn from_matrices(
        world_to_camera: [f32; 16],
        world_to_ndc: [f32; 16],
        size: [u32; 2],
    ) -> Result<Self, ProjectionError> {
        if !world_to_camera.iter().chain(&world_to_ndc).all(|v| v.is_finite()) {
            return Err(ProjectionError::Singular);
        }
        if [3, 7, 11].iter().any(|&i| world_to_camera[i].abs() > 1e-6)
            || (world_to_camera[15] - 1.).abs() > 1e-6
        {
            return Err(ProjectionError::Unsupported);
        }
        let p = projection_matrix(world_to_camera, world_to_ndc)?;
        // w must be proportional to camera-space Z, the two focal axes
        // must be independent and neither projected axis may translate
        // outside the perspective division. Principal shifts live in row 2.
        let scale = p[2][3];
        if scale.abs() < f64::MIN_POSITIVE {
            return Err(ProjectionError::Unsupported);
        }
        for x in [
            p[0][1], p[1][0], p[3][0], p[3][1], p[0][3], p[1][3], p[3][3],
        ] {
            if (x / scale).abs() > 1e-5 {
                return Err(ProjectionError::Unsupported);
            }
        }
        let [w, h] = size.map(f64::from);
        let out = Self::new(
            (p[0][0] / scale * w) as f32,
            (-p[1][1] / scale * h) as f32,
            (p[2][0] / scale * w) as f32,
            (p[2][1] / scale * h) as f32,
        )?;
        out.validate_grid(size)?;
        Ok(out)
    }

    pub fn validate_grid(self, size: [u32; 2]) -> Result<(), ProjectionError> {
        let [fx, fy, cx, cy] = self.pixels();
        for (n, f, c) in [(size[0], fx, cx), (size[1], fy, cy)] {
            let width = n as f32;
            if n < 2 || !(0.001..=100_000.).contains(&(f / width)) || c.abs() > width * 16. {
                return Err(ProjectionError::UnresolvedGrid);
            }
            let ray = |x: f32| (x - c) / f;
            if ray(0.5) >= ray(1.5) || ray(width - 1.5) >= ray(width - 0.5) {
                return Err(ProjectionError::UnresolvedGrid);
            }
        }
        Ok(())
    }

    /// Even an invalid measurement retains its ray. The two full-width
    /// differences then determine both pixel pitches independently of Z.
    pub fn sample(self, x: u32, y: u32, z: f32) -> [f32; 4] {
        let [fx, fy, cx, cy] = self.pixels();
        let valid = z.is_normal() && z > 0.;
        [
            (x as f32 + 0.5 - cx) / fx,
            (y as f32 + 0.5 - cy) / fy,
            if valid { z } else { 0. },
            f32::from(valid),
        ]
    }
}

fn projection_matrix(camera: [f32; 16], ndc: [f32; 16]) -> Result<[[f64; 4]; 4], ProjectionError> {
    // Solve camera * P = ndc, pivoting by row scale to avoid a distant
    // world-space camera origin dominating the three linear rows.
    let mut a = [[0.; 8]; 4];
    for (i, row) in a.iter_mut().enumerate() {
        for j in 0..4 {
            row[j] = f64::from(camera[i * 4 + j]);
            row[4 + j] = f64::from(ndc[i * 4 + j]);
        }
        let norm = row[..4].iter().map(|v| v.abs()).fold(0., f64::max);
        if norm == 0. {
            return Err(ProjectionError::Singular);
        }
        for v in row {
            *v /= norm;
        }
    }
    for col in 0..4 {
        let mut pivot = col;
        for j in col + 1..4 {
            if a[j][col].abs() > a[pivot][col].abs() {
                pivot = j;
            }
        }
        if a[pivot][col].abs() < 1e-10 {
            return Err(ProjectionError::Singular);
        }
        a.swap(pivot, col);
        let denominator = a[col][col];
        for x in &mut a[col] {
            *x /= denominator;
        }
        let normalized = a[col];
        for (i, row) in a.iter_mut().enumerate() {
            if i == col {
                continue;
            }
            let factor = row[col];
            for (x, y) in row.iter_mut().zip(normalized) {
                *x -= factor * y;
            }
        }
    }
    Ok(a.map(|r| [r[4], r[5], r[6], r[7]]))
}

#[cfg(test)]
mod tests {
    use super::*;
    const CAMERA: [f32; 16] = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 3., -2., 5., 1.,
    ];
    // fx = 1.5 width, fy = 2 height, principal point = (0.25,0.75).
    const NDC: [f32; 16] = [
        1.5, 0., 0., 0., 0., -2., 0., 0., 0.25, 0.75, 1., 1., 5.75, 7.75, 5., 5.,
    ];
    #[test]
    fn ambient_occlusion_recovers_off_axis_intrinsics_and_keeps_ray_on_missing_camera_z() {
        let p = Intrinsics::from_matrices(CAMERA, NDC, [100, 80]).unwrap();
        assert_eq!(p.pixels(), [150., 160., 25., 60.]);
        let sample = p.sample(24, 59, 8.);
        assert_eq!(sample, [-0.5 / 150., -0.5 / 160., 8., 1.]);
        for z in [0., -1., f32::INFINITY, f32::NAN] {
            assert_eq!(p.sample(24, 59, z), [sample[0], sample[1], 0., 0.]);
        }
    }
    #[test]
    fn ambient_occlusion_rejects_affine_and_singular_projection_evidence() {
        assert_eq!(
            Intrinsics::from_matrices([0.; 16], NDC, [32, 32]),
            Err(ProjectionError::Unsupported)
        );
        assert_eq!(
            Intrinsics::from_matrices(CAMERA, CAMERA, [32, 32]),
            Err(ProjectionError::Unsupported)
        );
        let mut singular = CAMERA;
        singular[0] = 0.;
        assert_eq!(
            Intrinsics::from_matrices(singular, NDC, [32, 32]),
            Err(ProjectionError::Singular)
        );
        let mut skew = NDC;
        skew[1] = 0.2;
        assert!(Intrinsics::from_matrices(CAMERA, skew, [32, 32]).is_err());
    }
}
