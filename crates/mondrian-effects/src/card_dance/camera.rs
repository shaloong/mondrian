//! Resolve the camera once on the host. World units are frame heights.
use super::{CardCamera, CardProjection};
use glam::{DMat3, DVec2, DVec3};

fn corner_pin(c: CardCamera, aspect: f64) -> Option<(DMat3, f64)> {
    let [a, b, d, e] = c.corners.map(|p| DVec2::from_array(p.map(f64::from)) / 256.);
    let edges = [b - a, e - b, d - e, a - d];
    let turns = std::array::from_fn::<_, 4, _>(|i| edges[i].perp_dot(edges[(i + 1) % 4]));
    if !turns.into_iter().all(|t| t > 1e-12) && !turns.into_iter().all(|t| t < -1e-12) {
        return None;
    }
    // Solve H*[u,v,1]. At the four corners the homogeneous denominators
    // are 1, 1+g, 1+h and 1+g+h. A convex pin has no interior pole.
    let residual = a - b - d + e;
    let determinant = (b - e).perp_dot(d - e);
    let g = residual.perp_dot(d - e) / determinant;
    let h = (b - e).perp_dot(residual) / determinant;
    let x = (b * (1. + g) - a).extend(g);
    let y = (d * (1. + h) - a).extend(h);
    let focal = if c.auto_focal {
        let physical = |v: DVec3| DVec2::new((v.x - 0.5 * v.z) * aspect, v.y - 0.5 * v.z);
        let square = -physical(x).dot(physical(y)) / (g * h);
        if square > 0. && square.is_finite() {
            square.sqrt().clamp(2. / 7., 200. / 7.)
        } else {
            2.
        }
    } else {
        f64::from(c.corner_focal) / 35.
    };
    Some((DMat3::from_cols(x, y, a.extend(1.)), focal))
}

/// Rows 0..3 produce homogeneous raster coordinates. Row 3 gives the
/// independent camera distance, including under orthographic projection.
pub(super) fn matrix(c: CardCamera, aspect: f32) -> [[f32; 4]; 4] {
    let aspect = f64::from(aspect);
    let [x, y, z] = c.rotation.map(|angle| f64::from(angle).rem_euclid(360.).to_radians());
    let rotations = [
        DMat3::from_rotation_x(-x),
        DMat3::from_rotation_y(-y),
        DMat3::from_rotation_z(-z),
    ];
    let rotation = c
        .order
        .indices()
        .into_iter()
        .fold(DMat3::IDENTITY, |r, i| rotations[i as usize] * r);
    let offset = DVec3::new(
        (0.5 - f64::from(c.position[0]) / 256.) * aspect,
        0.5 - f64::from(c.position[1]) / 256.,
        f64::from(c.distance),
    );
    let origin = if c.translate_first {
        rotation * offset
    } else {
        offset
    };
    let (warp, focal) = if c.projection == CardProjection::CornerPin {
        let Some(result) = corner_pin(c, aspect) else {
            return [[0.; 4]; 4];
        };
        result
    } else {
        (DMat3::IDENTITY, f64::from(c.focal_length) / 35.)
    };
    let orthographic = c.projection == CardProjection::Orthographic;
    let columns = [rotation.x_axis, rotation.y_axis, rotation.z_axis, origin];
    let projected = std::array::from_fn::<_, 4, _>(|i| {
        let p = columns[i];
        let w = if orthographic {
            if i == 3 {
                2.
            } else {
                0.
            }
        } else {
            p.z
        };
        let q = warp * DVec3::new(p.x * focal / aspect + 0.5 * w, p.y * focal + 0.5 * w, w);
        [q.x, q.y, q.z, p.z]
    });
    std::array::from_fn(|r| std::array::from_fn(|i| projected[i][r] as f32))
}
