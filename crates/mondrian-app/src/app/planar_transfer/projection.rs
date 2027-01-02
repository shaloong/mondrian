//! Convert an attachment from the measured encoded picture via sequence
//! space into the destination's *pre-placement* encoded picture.
use super::{invalid, Pair, Times};
use glam::{DAffine2, DVec2};
use mondrian_core::{ResolvedPictureGeometry, Result};
use mondrian_effects::tracking::planar::PlanarPose;

pub(super) struct Projection {
    source_display: DAffine2,
    encoded_target: DAffine2,
    pub(super) target_size: DVec2,
    indices: [usize; 9],
}

struct Picture {
    display: DAffine2,
    orientation: DAffine2,
    size: DVec2,
}

impl Picture {
    fn new(picture: ResolvedPictureGeometry) -> Result<Self> {
        let size = picture.encoded_resolution();
        if size.width < 2 || size.height < 2 {
            return Err(invalid(
                "Surface transfer requires two-dimensional pictures",
            ));
        }
        let size = DVec2::new(f64::from(size.width), f64::from(size.height));
        let [a, b, tx, c, d, ty] = picture.source_to_display_affine().map(f64::from);
        let display = DAffine2::from_cols_array(&[a, c, b, d, tx, ty]) * DAffine2::from_scale(size);
        let extent = DVec2::from_array(picture.display_extent());
        let orientation = DAffine2::from_scale(DVec2::ONE / extent) * display;
        if !orientation.is_finite() || (orientation.matrix2.determinant().abs() - 1.).abs() > 1e-5 {
            return Err(invalid("Invalid source display geometry"));
        }
        Ok(Self { display, orientation, size })
    }
}

impl Projection {
    pub(super) fn new(
        source: ResolvedPictureGeometry,
        target: ResolvedPictureGeometry,
    ) -> Result<Self> {
        let source = Picture::new(source)?;
        let target = Picture::new(target)?;
        // UV axes belong to the target image. Match the displayed corners of
        // both pictures before applying motion so an upright replacement stays
        // upright even if the source carries a quarter turn or reflection.
        let remap = source.orientation.inverse() * target.orientation;
        let mut indices = [0; 9];
        for (i, slot) in indices.iter_mut().enumerate() {
            let p = DVec2::new((i % 3) as f64, (i / 3) as f64) * 0.5;
            let q = remap.transform_point2(p) * 2.;
            let cell = q.round();
            if !q.is_finite()
                || (cell - q).abs().max_element() > 1e-5
                || cell.min_element() < 0.
                || cell.max_element() > 2.
            {
                return Err(invalid("Non-cardinal display orientation"));
            }
            *slot = cell.y as usize * 3 + cell.x as usize;
        }
        Ok(Self {
            source_display: source.display,
            encoded_target: target.display.inverse(),
            target_size: target.size,
            indices,
        })
    }

    pub(super) fn project(
        &self,
        pair: &Pair<'_>,
        times: Times,
        pose: PlanarPose,
    ) -> Result<[DVec2; 9]> {
        let placement = |matrix: glam::Mat3| -> Result<DAffine2> {
            let det = matrix.determinant();
            if !matrix.is_finite() || !det.is_finite() || det.abs() <= 1e-6 {
                return Err(invalid(
                    "Placement cannot be inverted for the surface transfer",
                ));
            }
            Ok(DAffine2::from_mat3(matrix.as_dmat3()))
        };
        let source = placement(pair.source.transform.evaluate_matrix(times.source))?;
        let target = placement(pair.target.transform.evaluate_matrix(times.target))?;
        let into_target = self.encoded_target * target.inverse() * source * self.source_display;
        let nodes = self.indices.map(|i| {
            let point = DVec2::from_array(pose.nodes()[i].map(f64::from));
            into_target.transform_point2(point)
        });
        if nodes.iter().any(|p| !p.is_finite()) {
            return Err(invalid("Non-finite destination surface"));
        }
        Ok(nodes)
    }
}

// The effect cannot grow the destination raster. A bounding rectangle alone
// would admit a diagonal surface entirely outside the visible square. Test
// each convex cell against it on both sets of separating axes.
pub(super) fn intersects_frame(nodes: &[DVec2; 9]) -> bool {
    [[0, 1, 4, 3], [1, 2, 5, 4], [3, 4, 7, 6], [4, 5, 8, 7]]
        .into_iter()
        .any(|cell| {
            let q = cell.map(|i| nodes[i]);
            [DVec2::X, DVec2::Y]
                .into_iter()
                .chain((0..4).map(|i| (q[(i + 1) % 4] - q[i]).perp()))
                .all(|axis| {
                    let (min, max) = q
                        .into_iter()
                        .map(|p| p.dot(axis))
                        .fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), v| {
                            (min.min(v), max.max(v))
                        });
                    let low = axis.x.min(0.) + axis.y.min(0.);
                    let high = axis.x.max(0.) + axis.y.max(0.);
                    max > low && min < high
                })
        })
}
