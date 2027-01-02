//! Resolve a single crop and smoothing strength per connected shot.
//! These are replay decisions. Tracking evidence and persisted poses never change.

use super::{
    Pose, PreparedSample, StabilizationError, StabilizationFraming, StabilizationMethod,
    StabilizationMotion, StabilizationSample, StabilizedView,
};

pub(super) struct Camera<'a> {
    pub segment: &'a [StabilizationSample],
    pub targets: &'a [Pose],
    pub aspect: f64,
    pub preserve_scale: bool,
}

impl Camera<'_> {
    fn adjusted(&self, index: usize, strength: f64) -> Option<StabilizedView> {
        if strength == 0. {
            return Some(StabilizedView::IDENTITY);
        }
        let original = self.segment[index].pose;
        let desired = self.targets[index];
        // Interpolate unwrapped roll and log scales in measurement space.
        // Blending homography entries would shrink or collapse a rotating shot.
        let target = Pose(std::array::from_fn(|i| {
            original.0[i] + strength * (desired.0[i] - original.0[i])
        }));
        original.correction(target, self.aspect, self.preserve_scale)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Adjustment {
    Locked,
    Translation,
    Camera,
}

#[derive(Clone, Copy)]
pub(super) enum Plan {
    Expose,
    Crop {
        aperture: f64,
        limit: f64,
        adjustment: Adjustment,
    },
}

impl Plan {
    pub(super) fn new(
        framing: StabilizationFraming,
        motion: StabilizationMotion,
        method: StabilizationMethod,
    ) -> Result<Self, StabilizationError> {
        let StabilizationFraming::AutoZoom { max_scale, action_safe_margin, crop_balance } =
            framing
        else {
            return Ok(Self::Expose);
        };
        if !max_scale.is_finite()
            || max_scale < 1.
            || !(0.0..=1.).contains(&action_safe_margin)
            || !(0.0..=1.).contains(&crop_balance)
        {
            return Err(StabilizationError::InvalidControls);
        }
        let adjustment = match (motion, method) {
            (StabilizationMotion::Lock, _) => Adjustment::Locked,
            (_, StabilizationMethod::Translation) => Adjustment::Translation,
            (_, StabilizationMethod::Similarity | StabilizationMethod::Perspective) => {
                Adjustment::Camera
            }
        };
        // Interpolate the retained field of view, so half the slider always
        // spends half the available crop, even at high magnifications.
        let limit = if matches!(adjustment, Adjustment::Locked) {
            max_scale
        } else {
            (1. - crop_balance + crop_balance / max_scale).recip().min(max_scale)
        };
        Ok(Self::Crop {
            aperture: 1. - action_safe_margin,
            limit,
            adjustment,
        })
    }

    pub(super) fn needs_targets(self) -> bool {
        matches!(self, Self::Crop { adjustment: Adjustment::Camera, .. })
    }

    pub(super) fn fit(
        self,
        samples: &mut [PreparedSample],
        camera: Camera<'_>,
        canceled: &mut impl FnMut() -> bool,
    ) -> Result<f64, StabilizationError> {
        let Self::Crop { aperture, limit, adjustment } = self else {
            return Ok(1.);
        };
        // Bound the velocity across the full aperture and every interpolation
        // interval. If |z_i| <= (1-sweep_i)/2 the implicit source scan stays
        // inside [-1/2,1/2]; each component moves at most sweep_i/2.
        let sweep = samples
            .iter()
            .map(|s| s.view.scan.sweep())
            .fold([0.0_f64; 2], |a, b| [a[0].max(b[0]), a[1].max(b[1])]);
        let usable = |strength: f64| sweep.map(|v| 1. - strength * v);
        let required = samples
            .iter()
            .map(|s| s.view.required_zoom(aperture, usable(1.)))
            .fold(1., f64::max);
        if matches!(adjustment, Adjustment::Locked) || required <= limit {
            return Ok(required.min(limit));
        }
        // Translation has no angular or projective terms. Solve exactly in
        // linear time, with no target storage and no camera recomposition.
        if matches!(adjustment, Adjustment::Translation) {
            let largest = samples
                .iter()
                .flat_map(|s| s.view.source_offset.into_iter().zip(sweep))
                .map(|(offset, extent)| 2. * offset.abs() + extent)
                .fold(0., f64::max);
            let gain = ((1. - aperture / limit) / largest).clamp(0., 1.);
            for sample in samples {
                sample.view.source_offset = sample.view.source_offset.map(|v| v * gain);
                sample.view.scan = sample.view.scan.scaled(gain);
            }
            return Ok(if aperture == 0. { 1. } else { limit });
        }

        // Search only under crop pressure. The lower endpoint is always a
        // verified solution, even when a projective path has multiple feasible
        // intervals. All samples use the same strength, including cut endpoints.
        debug_assert_eq!(camera.targets.len(), samples.len());
        let mut ok = 0.;
        let mut rejected = 1.;
        'search: for _ in 0..f32::MANTISSA_DIGITS {
            let trial = (ok + rejected) * 0.5;
            for i in 0..samples.len() {
                if i.is_multiple_of(128) && canceled() {
                    return Err(StabilizationError::Canceled);
                }
                if camera
                    .adjusted(i, trial)
                    .is_none_or(|v| v.required_zoom(aperture, usable(trial)) > limit)
                {
                    rejected = trial;
                    continue 'search;
                }
            }
            ok = trial;
        }
        let mut zoom = 1.0f64;
        for (i, sample) in samples.iter_mut().enumerate() {
            if i.is_multiple_of(128) && canceled() {
                return Err(StabilizationError::Canceled);
            }
            let scan = sample.view.scan.scaled(ok);
            sample.view = camera.adjusted(i, ok).ok_or(StabilizationError::InvalidAnalysis)?;
            sample.view.scan = scan;
            zoom = zoom.max(sample.view.required_zoom(aperture, usable(ok)));
        }
        Ok(zoom)
    }
}
