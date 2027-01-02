use super::{check, mesh, PlanarMode, PlanarPose, PlanarRequest, TrackingError, TrackingQuality};
use crate::tracking::{
    feature_coverage, fit_planar_homography, fit_translation, select_features, track_points,
    MaskTrackingSettings, Match, PointMatch, PointTrackingFrame, PointTrackingSettings,
    TrackingFrame, TrackingRegion, MIN_OBJECT_MATCHES, MIN_PLANAR_MATCHES,
};
use glam::Vec2;

pub(super) struct Features {
    frame: TrackingFrame,
    points: Vec<[f32; 2]>,
    region: TrackingRegion,
}

fn capacity(request: &PlanarRequest) -> usize {
    let (base, range) = match request.mode {
        PlanarMode::Point => (24, 32.),
        PlanarMode::Plane => (40, 64.),
        PlanarMode::Mesh => (80, 80.),
    };
    base + (request.precision * 0.01 * range).round() as usize
}

fn minimum(mode: PlanarMode) -> usize {
    match mode {
        PlanarMode::Point => MIN_OBJECT_MATCHES,
        PlanarMode::Plane => MIN_PLANAR_MATCHES,
        PlanarMode::Mesh => 18,
    }
}

pub(super) fn validate_quality(
    request: &PlanarRequest,
    q: TrackingQuality,
) -> Result<(), TrackingError> {
    let min_coverage = if request.mode == PlanarMode::Point {
        0.04
    } else {
        0.18
    };
    if usize::from(q.matched_features) > capacity(request)
        || usize::from(q.inlier_features) < minimum(request.mode)
        || !(0.55..=1.).contains(&q.inlier_ratio)
        || q.inlier_ratio != f32::from(q.inlier_features) / f32::from(q.matched_features)
        || !(min_coverage..=1.).contains(&q.feature_coverage)
        || !(0.0..=1.75).contains(&q.rms_error_px)
    {
        return Err(TrackingError::LowConfidence);
    }
    Ok(())
}

fn luma(
    input: &PointTrackingFrame,
    canceled: &mut impl FnMut() -> bool,
) -> Result<TrackingFrame, TrackingError> {
    let [kr, kg, kb] = input.working_space().luminance_coefficients().map(f64::from);
    let mut values = Vec::with_capacity(input.pixels().len());
    for block in input.pixels().chunks(4096) {
        check(canceled)?;
        values.extend(block.iter().map(|&[r, g, b, a]| {
            if a <= 0. {
                return 0.;
            }
            let y = kr * f64::from(r) + kg * f64::from(g) + kb * f64::from(b);
            y.clamp(-1e15, 1e15) as f32
        }));
    }
    Ok(TrackingFrame::new(input.width(), input.height(), values)?
        .with_coverage(input.pixels().iter().map(|p| p[3] > 0.)))
}

// Split the survey spatially before scoring. One high-contrast label may not
// consume the entire budget, even when it is the strongest texture in frame.
pub(super) fn features(
    input: &PointTrackingFrame,
    pose: PlanarPose,
    request: &PlanarRequest,
    canceled: &mut impl FnMut() -> bool,
) -> Result<Features, TrackingError> {
    let quad = pose.survey(request.expansion);
    let region = TrackingRegion {
        min: quad.into_iter().fold(Vec2::ONE, Vec2::min).max(Vec2::ZERO),
        max: quad.into_iter().fold(Vec2::ZERO, Vec2::max).min(Vec2::ONE),
    };
    let size = Vec2::new(input.width() as f32, input.height() as f32);
    let span = region.max - region.min;
    if (span * size).min_element() < 16. {
        return Err(TrackingError::InvalidRegion);
    }
    let frame = luma(input, canceled)?;
    let limit = capacity(request);
    let cells = (span * size / 48.).floor().clamp(Vec2::ONE, Vec2::splat(4.)).as_uvec2();
    let settings = MaskTrackingSettings {
        max_features: limit.clamp(16, 64) as u16,
        // Only the structure tensor needs a margin here. Matching clips its
        // own search window against the actual candidate image.
        search_radius: 2,
        patch_radius: 2,
        ..Default::default()
    };
    let stride = span / cells.as_vec2();
    let mut bins = Vec::new();
    for y in 0..cells.y {
        for x in 0..cells.x {
            let min = region.min + Vec2::new(x as f32, y as f32) * stride;
            let tile = TrackingRegion { min, max: min + stride };
            let candidates = match select_features(&frame, tile, settings, canceled) {
                Ok(candidates) => candidates,
                Err(TrackingError::InsufficientTexture | TrackingError::InvalidRegion) => continue,
                Err(e) => return Err(e),
            };
            let mut bin = Vec::new();
            for feature in candidates {
                let p = (Vec2::new(feature.x as f32, feature.y as f32) + Vec2::splat(0.5)) / size;
                if (0..4).all(|i| (quad[(i + 1) % 4] - quad[i]).perp_dot(p - quad[i]) >= 0.) {
                    bin.push(p);
                }
            }
            bins.push(bin);
        }
    }
    let mut points = Vec::with_capacity(limit);
    'survey: for rank in 0..usize::from(settings.max_features) {
        for bin in &bins {
            let Some(p) = bin.get(rank).copied() else {
                continue;
            };
            if points
                .iter()
                .all(|&v| ((Vec2::from_array(v) - p) * size).length_squared() >= 36.)
            {
                points.push(p.to_array());
                if points.len() == limit {
                    break 'survey;
                }
            }
        }
    }
    if points.len() < minimum(request.mode) {
        return Err(TrackingError::InsufficientTexture);
    }
    Ok(Features { frame, points, region })
}

impl Features {
    pub(super) fn advance(
        &self,
        previous: &PointTrackingFrame,
        image: &PointTrackingFrame,
        pose: PlanarPose,
        request: &PlanarRequest,
        canceled: &mut impl FnMut() -> bool,
    ) -> Result<(PlanarPose, TrackingQuality), TrackingError> {
        let settings = PointTrackingSettings {
            search_radius: request.search_radius(),
            ..Default::default()
        };
        let mut matches = Vec::with_capacity(self.points.len());
        for points in self.points.chunks(10) {
            let results = track_points(previous, image, points, settings, &mut *canceled)?;
            for (&from, observation) in points.iter().zip(results) {
                if let PointMatch::Tracked { position, confidence, .. } = observation
                    && confidence >= 0.25
                {
                    matches.push(Match {
                        from: from.map(f64::from),
                        to: position.map(f64::from),
                    });
                }
            }
        }
        if matches.len() < minimum(request.mode) || matches.len() * 3 < self.points.len() {
            return Err(TrackingError::InsufficientMatches);
        }
        let (transform, mut inliers, mut rms) = match request.mode {
            PlanarMode::Point => fit_translation(&self.frame, &matches)?,
            PlanarMode::Plane | PlanarMode::Mesh => {
                fit_planar_homography(&self.frame, &matches, canceled)?
            }
        };
        let next = match request.mode {
            PlanarMode::Mesh => {
                let size = [self.frame.width() as f64, self.frame.height() as f64];
                let prediction = pose.transform(transform)?;
                let result = mesh::refine(pose, prediction, transform, size, &matches, canceled)?;
                inliers = result.inliers;
                rms = result.rms;
                result.pose
            }
            mode => PlanarPose::replay(
                mode,
                PlanarPose::projective(request.corners)?,
                pose.transform(transform)?.0,
            )?,
        };
        // A diagonal streak can span the entire bounding rectangle but
        // cannot constrain perspective normal to that line. Check the
        // smaller covariance eigenvalue in region-relative coordinates.
        if request.mode != PlanarMode::Point {
            let extent = (self.region.max - self.region.min).as_dvec2();
            let points =
                || inliers.iter().map(|&i| glam::DVec2::from_array(matches[i].from) / extent);
            let n = inliers.len() as f64;
            let center = points().sum::<glam::DVec2>() / n;
            let [xx, yy, xy] = points().map(|p| p - center).fold([0.; 3], |[xx, yy, xy], p| {
                [xx + p.x * p.x, yy + p.y * p.y, xy + p.x * p.y]
            });
            let minor = 0.5 * (xx + yy - (xx - yy).hypot(2. * xy)) / n;
            if minor < 0.0036 {
                return Err(TrackingError::LowConfidence);
            }
        }
        let quality = TrackingQuality {
            matched_features: matches.len() as u16,
            inlier_features: inliers.len() as u16,
            inlier_ratio: inliers.len() as f32 / matches.len() as f32,
            rms_error_px: rms as f32,
            feature_coverage: feature_coverage(&matches, &inliers, self.region),
        };
        validate_quality(request, quality)?;
        Ok((next, quality))
    }
}
