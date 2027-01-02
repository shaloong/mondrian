//! Device controls and spatial dependencies for the complete colour grade.
use super::*;

/// Work required by the frozen grade, independent of backend allocations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorGradePlan {
    /// Read an eligible-neighbour mean before creative saturation.
    pub creative: bool,
    /// Median-filter the raw HSL selection.
    pub median: bool,
    /// Radius for each of the two mask box passes. Zero omits both.
    pub radius: u32,
    /// Use the full corrected neighbourhood within the effective selection.
    pub local: bool,
}

impl ColorGradePlan {
    /// An intermediate mask is only necessary for spatial refinement.
    #[must_use]
    pub const fn refine(self) -> bool {
        self.median || self.radius > 0
    }

    /// Save creative output for mask refinement or a second unsharp filter.
    #[must_use]
    pub const fn materialize(self) -> bool {
        self.local || self.refine()
    }

    /// Maximum distance to an actual input sample on either axis.
    #[must_use]
    pub fn halo(self) -> u32 {
        u32::from(self.creative) + (u32::from(self.median) + self.radius).max(u32::from(self.local))
    }

    /// One output, optional creative prepass and intermediate, then mask passes.
    #[must_use]
    pub fn draws(self) -> u32 {
        1 + u32::from(self.creative)
            + u32::from(self.materialize())
            + u32::from(self.refine())
            + u32::from(self.median)
            + 2 * u32::from(self.radius > 0)
    }
}

/// Uniform rows in the order consumed by the grading shader.
pub type ColorGradeControls = [[f32; 4]; 18];

impl IntegratedColorGrade {
    /// Eliminate unused neighbourhoods, including the local correction behind
    /// a constant zero mask and all local corrections in show-mask mode.
    #[must_use]
    pub fn device_plan(&self) -> ColorGradePlan {
        let p = self.parameters();
        let anchors = self.hsl_anchors_are_active();
        let refine = anchors && self.mask_is_needed();
        ColorGradePlan {
            creative: self.uses_spatial_sharpen(),
            median: refine && p.hsl_denoise != 0.,
            radius: if refine && p.hsl_blur > 0. {
                hsl_blur_radius(p.hsl_blur) as u32
            } else {
                0
            },
            local: !p.hsl_show_mask
                && p.hsl_correction_sharpen != 0.
                && (anchors || !p.hsl_invert_mask),
        }
    }

    /// Compile constants on the host. Working coefficients, anchor triplets
    /// and static exponential gains follow exactly the scalar arithmetic.
    #[must_use]
    pub fn gpu_controls(&self) -> ColorGradeControls {
        let flag = |enabled| if enabled { 1.0 } else { 0.0 };
        let row = |[r, g, b]: [f32; 3], v| [r, g, b, v];
        let anchor = |color: [f32; 4]| {
            let (h, s, l) = hsl_triplet([color[0], color[1], color[2]]);
            [h, s, l, flag(hsl_anchor_is_active(color))]
        };
        let p = self.parameters();
        let plan = self.device_plan();
        let profile = p.look.profile();
        let mix = if p.look == IntegratedColorLook::None {
            0.
        } else {
            p.look_intensity / 100.
        };
        [
            row(self.luminance, flag(self.tone_is_active())),
            row(self.apply_white_balance([1.; 3]), exp2(p.exposure)),
            row(
                self.apply_temperature_tint([1.; 3]),
                p.basic_saturation / 100.,
            ),
            [
                p.contrast / 150.,
                p.shadows / 150.,
                p.highlights / 150.,
                p.blacks / 150.,
            ],
            [
                p.whites / 150.,
                if p.high_dynamic_range {
                    p.basic_hdr_white
                } else {
                    0.
                },
                p.hdr_specular / 150.,
                INTEGRATED_COLOR_PIVOT,
            ],
            row(
                temperature_gains(profile.temperature, profile.tint),
                exp2(profile.exposure),
            ),
            [
                profile.contrast / 150.,
                profile.faded_film / 150.,
                profile.vibrance / 100.,
                profile.saturation / 100.,
            ],
            row(balance_gains(profile.tint_balance), mix),
            [
                p.faded_film / 150.,
                p.creative_sharpen / 100.,
                p.vibrance / 100.,
                p.creative_saturation / 100.,
            ],
            row(balance_gains(p.tint_balance), p.hsl_denoise / 100.),
            anchor(p.hsl_set_color),
            anchor(p.hsl_add_color),
            anchor(p.hsl_remove_color),
            [
                flag(p.hsl_show_mask),
                flag(p.hsl_invert_mask),
                flag(self.correction_is_active()),
                plan.radius as f32,
            ],
            row(
                temperature_gains(p.hsl_correction_temperature, p.hsl_correction_tint),
                p.hsl_correction_contrast / 150.,
            ),
            [
                p.hsl_correction_sharpen / 100.,
                p.hsl_correction_saturation / 100.,
                exp2(0.5 * p.vignette_amount),
                p.vignette_midpoint / 100.,
            ],
            [
                p.vignette_roundness / 100.,
                0.5 * (p.vignette_feather / 100.),
                flag(p.vignette_feather == 0.),
                flag(p.vignette_amount != 0.),
            ],
            [
                flag(plan.creative),
                flag(plan.materialize()),
                flag(plan.refine()),
                flag(plan.local),
            ],
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrated_grade_plan_prunes_unobserved_work_and_freezes_anchors() {
        let compile = |p| IntegratedColorGrade::new(p, WorkingColorSpace::LinearRec709).unwrap();
        let mut p = IntegratedColorParameters {
            hsl_denoise: 0.25,
            hsl_blur: 1000.,
            hsl_set_color: [0., 1., 0., 0.],
            ..Default::default()
        };
        let plan = compile(p).device_plan();
        assert_eq!((plan.halo(), plan.draws()), (0, 1));
        p.creative_sharpen = -25.;
        assert_eq!(compile(p).device_plan().draws(), 2);
        p.hsl_correction_sharpen = 75.;
        let plan = compile(p).device_plan();
        assert!(plan.local && plan.median && plan.creative);
        assert_eq!((plan.halo(), plan.draws()), (52, 7));
        let rows = compile(p).gpu_controls();
        assert_eq!(rows[10], [2. / 6., 1., 0.5, 1.]);
        assert_eq!(rows[13][3], 50.);
        p.hsl_show_mask = true;
        assert!(!compile(p).device_plan().local);
        p.hsl_set_color = [0.; 4];
        p.hsl_show_mask = false;
        assert_eq!(compile(p).device_plan().draws(), 3);
        p.hsl_invert_mask = true;
        assert_eq!(compile(p).device_plan().draws(), 2);
    }
}
